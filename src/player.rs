//! Media player — ffmpeg-subprocess based (Rust port of the Flyleaf player).
//!
//! Video: `ffmpeg -ss <pos> -i <file> -map 0:v:<idx> -vf fps=<fps> -f rawvideo
//! -pix_fmt rgb24 -` decoded frame-by-frame into a shared slot.
//! Audio: `ffmpeg -ss <pos> -i <file> -map 0:a:<idx> -f f32le -ar 48000 -ac 2 -`
//! streamed into a rodio Player on a dedicated thread.
//!
//! The video frame counter is the master clock; audio restarts from the same
//! position on play/seek (drift is acceptable — documented simplification of
//! Flyleaf's audio-master sync).
//!
//! Accurate vs imprecise seeking (C# `SeekAccurate`): accurate uses
//! `-ss` before `-i` with accurate seek (ffmpeg default); imprecise adds
//! `-noaccurate_seek` so output starts at the preceding keyframe.

use std::{
    collections::VecDeque,
    io::{BufRead, Read},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use image::RgbaImage;
use rodio::buffer::SamplesBuffer;

use crate::media::MediaInfo;

pub const STATUS_STOPPED: u8 = 0;
pub const STATUS_PAUSED: u8 = 1;
pub const STATUS_PLAYING: u8 = 2;

/// Commands sent to the controller thread.
enum Cmd {
    Open {
        path: String,
        info: Arc<MediaInfo>,
        audio_stream: u32,
        request_id: u64,
    },
    Play,
    Pause,
    Seek(i64, u64),
    Step(i64, u64),
    Stop,
    SetVolume(f32),
    /// C# `Player.Config.Player.SeekAccurate` ("Precise Seeking" checkbox /
    /// Shift-hold shortcut).
    SetAccurate(bool),
    Shutdown,
}

/// Shared state readable from the UI.
pub struct PlayerShared {
    pub status: AtomicU8,
    pub position_ticks: AtomicI64,
    pub duration_ticks: AtomicI64,
    pub frame: Mutex<Option<Arc<RgbaImage>>>,
    pub frame_counter: AtomicU64,
    /// True when the selected video stream is bt2020 (drives tonemap path).
    pub hdr: AtomicBool,
    /// fps × 1000 (AtomicF64 is unavailable on this toolchain).
    pub fps: AtomicI64,
    pub width: AtomicU32,
    pub height: AtomicU32,
    /// Monotonic token bumped whenever the frame slot changes, so the UI can
    /// cheaply detect "new frame available".
    pub frame_version: AtomicU64,
    /// Monotonic generation bumped before any handle is replaced, so readers
    /// from a superseded generation cannot publish frames or positions.
    pub generation: AtomicU64,
    /// Request ID of the most recent open/seek awaiting its first frame;
    /// 0 means no request is pending. Only the matching request may clear it.
    pub pending_request_id: AtomicU64,
    /// Next request ID to allocate.
    pub pending_seq: AtomicU64,
    confirmed: AtomicU64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DoneKind {
    Video,
    Audio,
}

/// A reader thread finished (EOF, spawn failure, or superseded). The
/// controller reaps the handles only for the current generation.
struct DoneEvent {
    generation: u64,
    request_id: Option<u64>,
    kind: DoneKind,
    /// Video only: a single-frame paused seek ending is not natural EOF.
    single_frame: bool,
}

/// Controller input: UI commands and generation-tagged reader completions.
enum Event {
    Cmd(Cmd),
    Done(DoneEvent),
}

fn allocate_pending_request(shared: &Arc<PlayerShared>) -> u64 {
    let id = shared.pending_seq.fetch_add(1, Ordering::Relaxed) + 1;
    shared.pending_request_id.store(id, Ordering::Relaxed);
    id
}

fn clear_pending_if(shared: &Arc<PlayerShared>, request_id: u64) {
    let _ = shared.pending_request_id.compare_exchange(request_id, 0, Ordering::AcqRel, Ordering::Relaxed);
}

fn clear_pending(shared: &Arc<PlayerShared>) {
    shared.pending_request_id.store(0, Ordering::Relaxed);
}

/// Stereo audio chunk: 0.25 s at 48 kHz (was 1 s).
const AUDIO_CHUNK_FRAMES: usize = 12_000;
/// Maximum buffered audio chunks in the rodio sink (~2 s at 0.25 s/chunk).
const AUDIO_QUEUE_MAX: usize = 8;

impl Drop for Player {
    fn drop(&mut self) { self.shutdown(); }
}

pub struct Player {
    shared: Arc<PlayerShared>,
    cmd_tx: Sender<Event>,
    /// Last frame version seen by the UI.
    seen_version: AtomicU64,
}

impl Player {
    pub fn new() -> Arc<Player> {
        let shared = Arc::new(PlayerShared {
            status: AtomicU8::new(STATUS_STOPPED),
            position_ticks: AtomicI64::new(0),
            duration_ticks: AtomicI64::new(0),
            frame: Mutex::new(None),
            frame_counter: AtomicU64::new(0),
            hdr: AtomicBool::new(false),
            fps: AtomicI64::new(30_000),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            frame_version: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            pending_request_id: AtomicU64::new(0),
            pending_seq: AtomicU64::new(0),
            confirmed: AtomicU64::new(0),
        });
        let (event_tx, event_rx) = mpsc::channel::<Event>();
        let inner = PlayerInner {
            shared: shared.clone(),
            event_rx,
            done_tx: event_tx.clone(),
            out_stream: None,
            state: PlayerState::default(),
        };
        let controller_shared = inner.shared.clone();
        thread::spawn(move || controller_loop(inner, controller_shared));
        Arc::new(Player {
            shared,
            cmd_tx: event_tx,
            seen_version: AtomicU64::new(0),
        })
    }

    pub fn shared(&self) -> &Arc<PlayerShared> {
        &self.shared
    }

    pub fn open(&self, path: String, info: Arc<MediaInfo>, audio_stream: u32) {
        let request_id = allocate_pending_request(&self.shared);
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::Open {
            path,
            info,
            audio_stream,
            request_id,
        }));
    }

    pub fn play(&self) {
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::Play));
    }

    pub fn pause(&self) {
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::Pause));
    }

    pub fn toggle_play(&self) {
        let status = self.shared.status.load(Ordering::Relaxed);
        if status == STATUS_PLAYING {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn seek(&self, ticks: i64) {
        self.send_seek(ticks);
    }

    fn send_seek(&self, ticks: i64) {
        let request_id = allocate_pending_request(&self.shared);
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::Seek(ticks, request_id)));
    }

    /// True from the moment open/seek is called until the most recent
    /// target's first frame is published, or its request fails/stops.
    /// Stale completions never clear a newer request.
    pub fn position_pending(&self) -> bool {
        self.shared.pending_request_id.load(Ordering::Acquire) != 0
    }

    pub fn seek_frame(&self, delta: i64) {
        let id = allocate_pending_request(&self.shared);
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::Step(delta, id)));
    }

    pub fn cancel_seek(&self) {
        self.pause();
        self.shared.pending_seq.fetch_add(1, Ordering::Relaxed);
        clear_pending(&self.shared);
    }

    pub fn confirmed(&self) -> bool {
        self.shared.confirmed.load(Ordering::Acquire) == self.shared.pending_seq.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::Stop));
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::SetVolume(volume)));
    }

    /// C# `SeekAccurate` toggle.
    pub fn set_accurate_seek(&self, accurate: bool) {
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::SetAccurate(accurate)));
    }

    pub fn shutdown(&self) {
        clear_pending(&self.shared);
        let _ = self.cmd_tx.send(Event::Cmd(Cmd::Shutdown));
    }

    pub fn is_playing(&self) -> bool {
        self.shared.status.load(Ordering::Relaxed) == STATUS_PLAYING
    }

    /// Returns Some(frame) when a new frame arrived since the last call.
    pub fn take_frame(&self) -> Option<Arc<RgbaImage>> {
        let version = self.shared.frame_version.load(Ordering::Relaxed);
        if version == self.seen_version.load(Ordering::Relaxed) {
            return None;
        }
        self.seen_version.store(version, Ordering::Relaxed);
        self.shared.frame.lock().ok().and_then(|f| f.clone())
    }

    /// Flyleaf `SeekBackward_`: snap to 5s grid, step back one period.
    pub fn seek_backward(&self) {
        let offset = 5 * 10_000_000;
        let pos = self.shared.position_ticks.load(Ordering::Relaxed);
        let target = (pos - (pos % offset) - offset).max(0);
        self.send_seek(target);
    }

    /// Flyleaf `SeekForward_`: snap to 5s grid, step forward one period.
    pub fn seek_forward(&self) {
        let offset = 5 * 10_000_000;
        let pos = self.shared.position_ticks.load(Ordering::Relaxed);
        let target = pos - (pos % offset) + offset;
        let dur = self.shared.duration_ticks.load(Ordering::Relaxed);
        if target > dur && dur > 0 {
            return;
        }
        self.send_seek(target);
    }
}

#[derive(Default)]
struct PlayerState {
    path: String,
    info: Option<Arc<MediaInfo>>,
    audio_stream: u32,
    accurate_seek: bool,
    precise_override: bool,
    volume: f32,
    /// Next Play resumes from a paused-seek target: force accurate decoding.
    resume_accurate: bool,
    /// Pending request ID processed by the controller and still awaiting
    /// acknowledgment. Future allocations not yet processed are never
    /// transferred or cleared by Play/Pause/Stop.
    processed_pending_id: Option<u64>,
    pending_target: i64,
    /// True when the current video reader reached natural EOF.
    hit_eof: bool,
}

struct VideoHandle {
    child: Child,
    reader: thread::JoinHandle<()>,
    start_ticks: i64,
}

fn generation_is_current(gen: u64, shared: &PlayerShared) -> bool {
    shared.generation.load(Ordering::Relaxed) == gen
}

fn spawn_video(
    shared: &Arc<PlayerShared>,
    state: &PlayerState,
    start_ticks: i64,
    generation: u64,
    single_frame: bool,
    accurate: bool,
    request_id: Option<u64>,
    done_tx: mpsc::Sender<Event>,
) -> Result<VideoHandle> {
    let info = state.info.as_ref().context("no media info")?;
    info.video_stream.as_ref().context("no video stream")?;
    let mut cmd = Command::new(crate::media::ffmpeg_bin_path());
    crate::media::no_window(&mut cmd);
    cmd.args(["-hide_banner", "-nostats", "-loglevel", "info", "-copyts", "-start_at_zero"]);
    // Final seeks (paused or playing) and their resume decode accurately
    // to the target; -noaccurate_seek only applies to non-final playback.
    if !accurate {
        cmd.args(["-noaccurate_seek"]);
    }
    cmd.arg("-ss").arg(format!("{}", start_ticks as f64 / 10_000_000.0));
    cmd.arg("-i").arg(state.path.clone());
    cmd.arg("-map").arg("0:v:0");
    if single_frame {
        cmd.args(["-frames:v", "1"]);
    }
    // Input -ss rounds to the stream time base. Exclude the current picture
    // explicitly for forward steps even when that rounding lands on it.
    let filter = if single_frame {
        format!("settb=1/10000000,trim=start_pts={start_ticks},showinfo=checksum=0")
    } else { PICTURE_TIMES.to_owned() };
    cmd.args(["-vf", &filter, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd.spawn().context("spawn video ffmpeg")?;
    let stdout = child.stdout.take().context("no stdout")?;
    let stderr = child.stderr.take().context("no timestamps")?;
    let (tx, times) = mpsc::channel();
    thread::spawn(move || {
        for pts in picture_times(stderr) {
            if tx.send(pts).is_err() { break; }
        }
    });

    let shared2 = shared.clone();
    let w = shared.width.load(Ordering::Relaxed);
    let h = shared.height.load(Ordering::Relaxed);

    let gen = generation;
    let req = request_id;
    let first_published = false;
    let single_frame_flag = single_frame;
    let reader = thread::spawn(move || {
        let mut first_published = first_published;
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 3];
        let mut reader = std::io::BufReader::new(stdout);

        // Anchor pacing at the first received frame, not at spawn: a slow
        // seek must not be "caught up" by bursting the schedule.
        let mut anchor = None;
        loop {
            if read_exact(&mut reader, &mut buf).is_err() {
                break;
            }
            if !generation_is_current(gen, &shared2) {
                break;
            }
            let Ok(pos) = times.recv() else { break };
            let (origin, clock) = *anchor.get_or_insert_with(|| (pos, Instant::now()));
            let target = Duration::from_secs_f64((pos - origin).max(0) as f64 / 10_000_000.0);
            while let Some(left) = target.checked_sub(clock.elapsed()) {
                if !generation_is_current(gen, &shared2) { return; }
                thread::sleep(left.min(Duration::from_millis(10)));
            }
            // rgb24 → rgba
            let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for px in buf.chunks_exact(3) {
                rgba.push(px[0]);
                rgba.push(px[1]);
                rgba.push(px[2]);
                rgba.push(255);
            }
            if let Some(img) = RgbaImage::from_raw(w, h, rgba) {
                if let Ok(mut slot) = shared2.frame.lock() {
                    if generation_is_current(gen, &shared2) {
                        *slot = Some(Arc::new(img));
                        shared2.frame_counter.fetch_add(1, Ordering::Relaxed);
                        shared2.frame_version.fetch_add(1, Ordering::Relaxed);

                        shared2.position_ticks.store(pos, Ordering::Relaxed);
                        if !first_published {
                            first_published = true;
                            if let Some(id) = req {
                                shared2.confirmed.store(id, Ordering::Release);
                                clear_pending_if(&shared2, id);
                            }
                        }
                    } else {
                        break;
                    }
                }
            }
        }
        let _ = done_tx.send(Event::Done(DoneEvent {
            generation: gen,
            request_id: req,
            kind: DoneKind::Video,
            single_frame: single_frame_flag,
        }));
    });

    Ok(VideoHandle {
        child,
        reader,
        start_ticks,
    })
}

// Keep decoder PTS in the same 100 ns units as marks, even for VFR recordings.
const PICTURE_TIMES: &str = "settb=1/10000000,showinfo=checksum=0";

fn picture_times(stderr: impl Read) -> impl Iterator<Item = i64> {
    std::io::BufReader::new(stderr).split(b'\n').map_while(Result::ok).filter_map(|bytes| {
        let line = std::str::from_utf8(&bytes).ok()?;
        if !line.contains("Parsed_showinfo") { return None; }
        line.split_once(" pts:")?.1.split_whitespace().next()?.parse().ok()
    })
}

// Decode timestamps only, not a buffer of full-size pictures in reverse order.
fn previous_picture(path: &str, pos: i64, shared: &PlayerShared, id: u64) -> Option<i64> {
    if pos <= 0 { return Some(0); }
    let mut window = 5_000_000;
    loop {
        let start = (pos - window).max(0);
        let mut cmd = Command::new(crate::media::ffmpeg_bin_path());
        crate::media::no_window(&mut cmd);
        let mut child = cmd.args(["-nostats", "-hide_banner", "-copyts", "-start_at_zero", "-ss"])
            .arg(format!("{:.7}", start as f64 / 1e7)).arg("-i").arg(path)
            .args(["-map", "0:v:0", "-vf"]).arg(format!("trim=end={:.7},{PICTURE_TIMES}", pos as f64 / 1e7))
            .args(["-f", "null", "-"]).stderr(Stdio::piped()).spawn().ok()?;
        let stderr = child.stderr.take()?;
        let reader = thread::spawn(move || picture_times(stderr).filter(|&t| t < pos).last());
        while matches!(child.try_wait(), Ok(None)) && shared.pending_request_id.load(Ordering::Acquire) == id {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = child.kill();
        let status = child.wait().ok()?;
        let previous = reader.join().ok()?;
        if !status.success() { return None; }
        if previous.is_some() { return previous; }
        if start == 0 { return Some(0); }
        window = window.saturating_mul(4);
    }
}

/// Fill as much of buf as the reader yields, returning the byte count.
/// A short final chunk (EOF/error) is returned instead of discarded.
fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    filled
}

fn read_exact(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof")),
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

struct AudioHandle {
    child: Child,
    reader: thread::JoinHandle<()>,
    sink: Arc<rodio::Player>,
    /// Set before sink.stop() so a reader mid-append cannot append after
    /// cancellation.
    cancelled: Arc<AtomicBool>,
}

/// Wait until already-queued audio has played out, unless superseded or
/// cancelled. Only called after natural EOF, so cancellation still
/// discards the tail immediately.
fn drain_audio_tail(sink: &rodio::Player, shared: &Arc<PlayerShared>, generation: u64, cancelled: &AtomicBool) {
    while sink.len() > 0 && generation_is_current(generation, shared) && !cancelled.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(25));
    }
}

fn spawn_audio(shared: &Arc<PlayerShared>, state: &PlayerState, start_ticks: i64, generation: u64, accurate: bool, done_tx: mpsc::Sender<Event>, out_stream: &mut Option<rodio::MixerDeviceSink>) -> Option<AudioHandle> {
    let info = state.info.as_ref()?;
    if info.audio_streams.is_empty() {
        return None;
    }
    // ffmpeg's `0:a:N` counts AUDIO streams only; `stream_index` is the global
    // index, so map by position within the audio stream list.
    let pos = info
        .audio_streams
        .iter()
        .position(|a| a.stream_index == state.audio_stream)
        .unwrap_or(0);

    let mut cmd = Command::new(crate::media::ffmpeg_bin_path());
    crate::media::no_window(&mut cmd);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if !accurate {
        cmd.args(["-noaccurate_seek"]);
    }
    cmd.arg("-ss").arg(format!("{}", start_ticks as f64 / 10_000_000.0));
    cmd.arg("-i").arg(state.path.clone());
    cmd.arg("-map").arg(format!("0:a:{}", pos));
    cmd.args(["-f", "f32le", "-ar", "48000", "-ac", "2", "-"]);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());

    // Reuse one output stream for every seek; only the sink is recreated.
    if out_stream.is_none() {
        *out_stream = Some(rodio::DeviceSinkBuilder::open_default_sink().ok()?);
    }
    let sink = Arc::new(rodio::Player::connect_new(out_stream.as_ref().unwrap().mixer()));
    sink.set_volume(state.volume);

    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;

    let sink2 = Arc::clone(&sink);
    let shared2 = shared.clone();
    let gen = generation;
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled2 = cancelled.clone();
    let reader = thread::spawn(move || {
        let chunk = AUDIO_CHUNK_FRAMES * 2 * std::mem::size_of::<f32>(); // 0.25 s stereo
        let mut reader = std::io::BufReader::new(stdout);
        let mut natural_eof = false;
        loop {
            let mut bytes = vec![0u8; chunk];
            // Submit a short final chunk instead of discarding it.
            let filled = read_up_to(&mut reader, &mut bytes);
            if filled == 0 {
                if generation_is_current(gen, &shared2) && !cancelled2.load(Ordering::Relaxed) {
                    natural_eof = true;
                }
                break;
            }
            if !generation_is_current(gen, &shared2) || cancelled2.load(Ordering::Relaxed) {
                break;
            }
            // Bound the sink queue: pause reading (ffmpeg blocks on the pipe)
            // while the queue is full instead of appending without limit.
            while sink2.len() >= AUDIO_QUEUE_MAX {
                if !generation_is_current(gen, &shared2) || cancelled2.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            if !generation_is_current(gen, &shared2) || cancelled2.load(Ordering::Relaxed) {
                break;
            }
            let complete_bytes = filled - (filled % 4);
            let frame_count = complete_bytes / 8;
            if frame_count == 0 {
                if generation_is_current(gen, &shared2) && !cancelled2.load(Ordering::Relaxed) {
                    natural_eof = true;
                }
                break;
            }
            let mut buf = vec![0f32; frame_count * 2];
            for (i, b) in bytes[..complete_bytes].chunks_exact(4).enumerate() {
                buf[i] = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            sink2.append(SamplesBuffer::new(rodio::nz!(2), rodio::nz!(48000), buf));
        }
        // Let queued tail play out before reporting completion, so the
        // controller does not stop the sink on the last samples.
        if natural_eof {
            drain_audio_tail(&sink2, &shared2, gen, &cancelled2);
        }
        let _ = done_tx.send(Event::Done(DoneEvent {
            generation: gen,
            request_id: None,
            kind: DoneKind::Audio,
            single_frame: false,
        }));
    });

    Some(AudioHandle { child, reader, sink, cancelled })
}

struct PlayerInner {
    shared: Arc<PlayerShared>,
    event_rx: Receiver<Event>,
    done_tx: mpsc::Sender<Event>,
    out_stream: Option<rodio::MixerDeviceSink>,
    state: PlayerState,
}

fn kill_video_handle(video: &mut Option<VideoHandle>) {
    if let Some(mut h) = video.take() {
        let _ = h.child.kill();
        let _ = h.child.wait();
        let _ = h.reader.join();
    }
}

fn kill_audio_handle(audio: &mut Option<AudioHandle>) {
    if let Some(mut h) = audio.take() {
        // Flag first, then stop the sink, so the reader cannot append
        // after cancellation; killing the child unblocks its read.
        h.cancelled.store(true, Ordering::Relaxed);
        h.sink.stop();
        let _ = h.child.kill();
        let _ = h.child.wait();
        let _ = h.reader.join();
    }
}

/// Whether a video completion should cancel audio. Streaming (non
/// single-frame) EOF must not: the audio reader drains its queued
/// tail itself and then reports Done, which reaps its handle.
/// Only a single-frame (paused) completion cancels audio.
fn video_done_cancels_audio(single_frame: bool) -> bool {
    single_frame
}

/// Drain already-queued Seek commands, keeping the last target and
/// preserving any non-Seek command in order. Stops at the first
/// non-Seek command (never coalescing across Open/Play/Pause/etc.)
/// and collects reader completions for later handling.
fn drain_seeks(rx: &Receiver<Event>, first: (i64, u64), done_pending: &mut VecDeque<DoneEvent>) -> ((i64, u64), Vec<Cmd>) {
    let mut target = first;
    let mut rest = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(Event::Cmd(Cmd::Seek(t, id))) => target = (t, id),
            Ok(Event::Cmd(other)) => {
                rest.push(other);
                break;
            }
            Ok(Event::Done(d)) => done_pending.push_back(d),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    (target, rest)
}

fn controller_loop(mut inner: PlayerInner, shared: Arc<PlayerShared>) {
    let mut video: Option<VideoHandle> = None;
    let mut audio: Option<AudioHandle> = None;
    let mut pending: VecDeque<Cmd> = VecDeque::new();
    let mut done_pending: VecDeque<DoneEvent> = VecDeque::new();
    let mut generation: u64 = 0;
    let bump_generation = |generation: &mut u64| -> u64 {
        *generation = generation.wrapping_add(1);
        shared.generation.store(*generation, Ordering::Relaxed);
        *generation
    };

    loop {
        // Reader completions first: reap the current generation promptly,
        // ignore superseded ones.
        if let Some(done) = done_pending.pop_front() {
            if done.generation == generation {
                match done.kind {
                    DoneKind::Video => {
                        kill_video_handle(&mut video);
                        // Streaming EOF: leave audio running so its reader
                        // drains the queued tail naturally (no generation
                        // bump / cancellation). Its Done reaps the handle;
                        // an explicit command (Play/Pause/Stop/Seek)
                        // still bumps the generation and kills it.
                        if video_done_cancels_audio(done.single_frame) {
                            kill_audio_handle(&mut audio);
                        }
                        if let Some(id) = done.request_id {
                            clear_pending_if(&shared, id);
                        }
                        // Reader finished: the processed request is no
                        // longer awaiting ack. Only a streaming reader
                        // reaching EOF marks natural EOF (a paused
                        // single-frame seek must resume from its target).
                        inner.state.processed_pending_id = None;
                        if !done.single_frame {
                            inner.state.hit_eof = true;
                        }
                        // EOF / decoder failure: not still playing.
                        shared.status.store(STATUS_PAUSED, Ordering::Relaxed);
                    }
                    DoneKind::Audio => {
                        kill_audio_handle(&mut audio);
                    }
                }
            }
            continue;
        }
        let cmd = match pending.pop_front() {
            Some(c) => c,
            None => match inner.event_rx.recv() {
                Ok(Event::Cmd(c)) => c,
                Ok(Event::Done(d)) => {
                    done_pending.push_back(d);
                    continue;
                }
                Err(_) => break,
            },
        };
        match cmd {
            Cmd::Open { path, info, audio_stream, request_id } => {
                let _ = bump_generation(&mut generation);
                kill_video_handle(&mut video);
                kill_audio_handle(&mut audio);
                inner.state.resume_accurate = false;
                inner.state.processed_pending_id = None;
                inner.state.hit_eof = false;
                inner.state.path = path;
                shared.duration_ticks.store(info.duration_ticks, Ordering::Relaxed);
                let vid = info.video_stream.clone().unwrap_or_default();
                shared.width.store(vid.width, Ordering::Relaxed);
                shared.height.store(vid.height, Ordering::Relaxed);
                shared.fps.store(
                    (crate::media::parse_fps(&vid.average_fps).max(1.0) * 1000.0) as i64,
                    Ordering::Relaxed,
                );
                shared.hdr.store(
                    info.video_stream
                        .as_ref()
                        .map(|v| v.color_space == "bt2020")
                        .unwrap_or(false),
                    Ordering::Relaxed,
                );
                shared.position_ticks.store(0, Ordering::Relaxed);
                if let Ok(mut slot) = shared.frame.lock() {
                    *slot = None;
                }
                shared.frame_version.fetch_add(1, Ordering::Relaxed);
                inner.state.info = Some(info);
                inner.state.audio_stream = audio_stream;
                shared.status.store(STATUS_STOPPED, Ordering::Relaxed);
                if shared.width.load(Ordering::Relaxed) > 0 && shared.pending_request_id.load(Ordering::Acquire) == request_id {
                    pending.push_front(Cmd::Seek(0, request_id));
                } else {
                    clear_pending_if(&shared, request_id);
                }
            }
            Cmd::Play => {
                if inner.state.info.is_none() {
                    continue;
                }
                // Duplicate Play while already playing must not spawn a second
                // decoder/sink.
                if shared.status.load(Ordering::Relaxed) == STATUS_PLAYING && video.is_some() {
                    continue;
                }
                let accurate = inner.state.accurate_seek || inner.state.resume_accurate;
                // Transfer only a processed pending request that is still
                // pending; a future (unprocessed) allocation stays owned
                // by its own seek/open.
                let transferred_id = match inner.state.processed_pending_id {
                    Some(id) if shared.pending_request_id.load(Ordering::Relaxed) == id => Some(id),
                    _ => None,
                };
                let gen = bump_generation(&mut generation);
                kill_video_handle(&mut video);
                kill_audio_handle(&mut audio);
                let pos = shared.position_ticks.load(Ordering::Relaxed);
                let dur = shared.duration_ticks.load(Ordering::Relaxed);
                // Natural EOF: last frame timestamp is below duration,
                // so replay needs the tracked EOF, not only pos >= dur.
                if inner.state.hit_eof || (pos >= dur && dur > 0) {
                    shared.position_ticks.store(0, Ordering::Relaxed);
                }
                let start = if transferred_id.is_some() {
                    inner.state.pending_target
                } else {
                    shared.position_ticks.load(Ordering::Relaxed)
                };
                match spawn_video(&shared, &inner.state, start, gen, false, accurate, transferred_id, inner.done_tx.clone()) {
                    Ok(h) => {
                        video = Some(h);
                        if let Some(h) = spawn_audio(&shared, &inner.state, start, gen, accurate, inner.done_tx.clone(), &mut inner.out_stream) {
                            audio = Some(h);
                        }
                        inner.state.hit_eof = false;
                        shared.status.store(STATUS_PLAYING, Ordering::Relaxed);
                    }
                    Err(_) => {
                        shared.status.store(STATUS_PAUSED, Ordering::Relaxed);
                        if let Some(id) = transferred_id {
                            clear_pending_if(&shared, id);
                        }
                        inner.state.processed_pending_id = None;
                    }
                }
                inner.state.resume_accurate = false;
            }
            Cmd::Pause => {
                let _ = bump_generation(&mut generation);
                kill_video_handle(&mut video);
                kill_audio_handle(&mut audio);
                // Resolve only the processed pending request cancelled
                // here; future allocations keep their pending state.
                if let Some(id) = inner.state.processed_pending_id.take() {
                    clear_pending_if(&shared, id);
                }
                shared.status.store(STATUS_PAUSED, Ordering::Relaxed);
            }
            Cmd::Step(delta, id) => {
                let pos = shared.position_ticks.load(Ordering::Relaxed);
                bump_generation(&mut generation);
                kill_video_handle(&mut video);
                kill_audio_handle(&mut audio);
                shared.status.store(STATUS_PAUSED, Ordering::Relaxed);
                let target = if delta < 0 {
                    previous_picture(&inner.state.path, pos, &shared, id)
                } else {
                    // Advance past the current picture, not by an average frame.
                    Some(pos.saturating_add(1))
                };
                if let Some(t) = target {
                    pending.push_front(Cmd::Seek(t, id));
                } else {
                    clear_pending_if(&shared, id);
                }
            }
            Cmd::Seek(first, first_id) => {
                let ((raw, request_id), rest) = drain_seeks(&inner.event_rx, (first, first_id), &mut done_pending);
                pending.extend(rest);
                let duration = shared.duration_ticks.load(Ordering::Relaxed).max(0);
                let mut target = raw.clamp(0, duration);
                if duration > 0 && target == duration {
                    let Some(last) = previous_picture(&inner.state.path, duration, &shared, request_id) else {
                        clear_pending_if(&shared, request_id);
                        continue;
                    };
                    target = last;
                }
                inner.state.hit_eof = false;
                let gen = bump_generation(&mut generation);
                kill_video_handle(&mut video);
                kill_audio_handle(&mut audio);
                // Only a published picture may move the decoder clock. Play can
                // inherit an in-flight seek without exposing it as a decoded PTS.
                inner.state.pending_target = target;
                let playing = shared.status.load(Ordering::Relaxed) == STATUS_PLAYING;
                if playing {
                    // Final seek: accurate decoding, for video and audio.
                    match spawn_video(&shared, &inner.state, target, gen, false, true, Some(request_id), inner.done_tx.clone()) {
                        Ok(h) => {
                            video = Some(h);
                            inner.state.processed_pending_id = Some(request_id);
                            if let Some(h) = spawn_audio(&shared, &inner.state, target, gen, true, inner.done_tx.clone(), &mut inner.out_stream) {
                                audio = Some(h);
                            }
                        }
                        Err(_) => {
                            shared.status.store(STATUS_PAUSED, Ordering::Relaxed);
                            inner.state.processed_pending_id = None;
                            clear_pending_if(&shared, request_id);
                        }
                    }
                } else if inner.state.info.is_some() {
                    // Paused: exactly one frame, asynchronously, no sleep.
                    // The handle is kept so the next command cancels it.
                    match spawn_video(&shared, &inner.state, target, gen, true, true, Some(request_id), inner.done_tx.clone()) {
                        Ok(h) => {
                            video = Some(h);
                            inner.state.processed_pending_id = Some(request_id);
                            inner.state.resume_accurate = true;
                        }
                        Err(_) => {
                            inner.state.processed_pending_id = None;
                            clear_pending_if(&shared, request_id);
                            inner.state.resume_accurate = false;
                        }
                    }
                } else {
                    inner.state.processed_pending_id = None;
                    clear_pending_if(&shared, request_id);
                }
            }
            Cmd::Stop => {
                let _ = bump_generation(&mut generation);
                kill_video_handle(&mut video);
                kill_audio_handle(&mut audio);
                inner.state.resume_accurate = false;
                shared.position_ticks.store(0, Ordering::Relaxed);
                if let Ok(mut slot) = shared.frame.lock() {
                    *slot = None;
                }
                shared.frame_version.fetch_add(1, Ordering::Relaxed);
                shared.status.store(STATUS_STOPPED, Ordering::Relaxed);
                // Resolve only the processed pending request; future
                // allocations are not yet owned by the controller.
                if let Some(id) = inner.state.processed_pending_id.take() {
                    clear_pending_if(&shared, id);
                }
            }
            Cmd::SetVolume(v) => {
                inner.state.volume = v.clamp(0.0, 1.5);
                if let Some(h) = audio.as_mut() {
                    h.sink.set_volume(inner.state.volume);
                }
            }
            Cmd::SetAccurate(accurate) => {
                inner.state.accurate_seek = accurate;
            }
            Cmd::Shutdown => {
                let _ = bump_generation(&mut generation);
                kill_video_handle(&mut video);
                kill_audio_handle(&mut audio);
                clear_pending(&shared);
                break;
            }
        }
    }
}

/// Volume mapping: C# slider uses 0..=VolumeMax (Flyleaf default 100) mapped to
/// rodio 0..=1.
pub fn volume_from_slider(value: f32, max: f32) -> f32 {
    (value / max.max(1.0)).clamp(0.0, 1.0)
}

pub fn slider_from_volume(volume: f32, max: f32) -> f32 {
    volume.clamp(0.0, 1.0) * max
}

/// Simple rate limiter used by the UI tick loop (kept here to document the
/// 100ms cadence chosen for frame/position polling).
#[allow(dead_code)]
fn ui_tick_interval() -> Duration {
    Duration::from_millis(100)
}

/// Helper: wall-clock anchor for position interpolation when paused.
#[allow(dead_code)]
struct PauseClock {
    at: Instant,
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn wait_until<F: Fn() -> bool>(cond: F) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        cond()
    }

    #[test]
    fn drain_seeks_keeps_last_and_preserves_non_seek_order() {
        let (tx, rx) = mpsc::channel::<Event>();
        tx.send(Event::Cmd(Cmd::Seek(1, 1))).unwrap();
        tx.send(Event::Cmd(Cmd::Seek(2, 2))).unwrap();
        tx.send(Event::Cmd(Cmd::Seek(3, 3))).unwrap();
        let ((target, id), rest) = drain_seeks(&rx, (1, 1), &mut VecDeque::new());
        assert_eq!((target, id), (3, 3));
        assert!(rest.is_empty());

        // Stop at the first non-Seek: the later Seek must stay queued
        // after Play, not be coalesced into this seek.
        let (tx, rx) = mpsc::channel::<Event>();
        tx.send(Event::Cmd(Cmd::Seek(10, 10))).unwrap();
        tx.send(Event::Cmd(Cmd::Play)).unwrap();
        tx.send(Event::Cmd(Cmd::Seek(20, 20))).unwrap();
        let ((target, id), rest) = drain_seeks(&rx, (10, 10), &mut VecDeque::new());
        assert_eq!((target, id), (10, 10));
        assert_eq!(rest.len(), 1);
        assert!(matches!(rest[0], Cmd::Play));
        // The later Seek stays in the channel, behind Play.
        assert!(matches!(rx.try_recv(), Ok(Event::Cmd(Cmd::Seek(20, 20)))));
    }

    #[test]
    fn generation_gate_rejects_superseded_readers() {
        let shared = Arc::new(PlayerShared {
            status: AtomicU8::new(STATUS_STOPPED),
            position_ticks: AtomicI64::new(0),
            duration_ticks: AtomicI64::new(0),
            frame: Mutex::new(None),
            frame_counter: AtomicU64::new(0),
            hdr: AtomicBool::new(false),
            fps: AtomicI64::new(30_000),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            frame_version: AtomicU64::new(0),
            generation: AtomicU64::new(2),
            pending_request_id: AtomicU64::new(0),
            pending_seq: AtomicU64::new(0),
            confirmed: AtomicU64::new(0),
        });
        assert!(generation_is_current(2, &shared));
        assert!(!generation_is_current(1, &shared));
        assert_eq!(AUDIO_CHUNK_FRAMES, 12_000);
        assert_eq!(AUDIO_QUEUE_MAX, 8);
    }

    #[test]
    fn pending_request_ids_are_monotonic_and_only_matching_id_clears() {
        // Deterministic replacement for the racy immediate pending checks:
        // the controller may clear a no-video open/seek before the caller
        // can observe it, so allocation/clearing semantics are tested here
        // on shared state alone, without threads.
        let shared = Arc::new(PlayerShared {
            status: AtomicU8::new(STATUS_STOPPED),
            position_ticks: AtomicI64::new(0),
            duration_ticks: AtomicI64::new(0),
            frame: Mutex::new(None),
            frame_counter: AtomicU64::new(0),
            hdr: AtomicBool::new(false),
            fps: AtomicI64::new(30_000),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            frame_version: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            pending_request_id: AtomicU64::new(0),
            pending_seq: AtomicU64::new(0),
            confirmed: AtomicU64::new(0),
        });
        let first = allocate_pending_request(&shared);
        assert_eq!(first, 1);
        assert_eq!(shared.pending_request_id.load(Ordering::Relaxed), first);
        let second = allocate_pending_request(&shared);
        assert_eq!(second, 2);
        assert_eq!(shared.pending_request_id.load(Ordering::Relaxed), second);
        // A stale completion must not clear the newer request.
        clear_pending_if(&shared, first);
        assert_eq!(shared.pending_request_id.load(Ordering::Relaxed), second);
        // Only the matching request clears it.
        clear_pending_if(&shared, second);
        assert_eq!(shared.pending_request_id.load(Ordering::Relaxed), 0);
        // Unconditional clear (shutdown path) clears any current request.
        let third = allocate_pending_request(&shared);
        assert_eq!(shared.pending_request_id.load(Ordering::Relaxed), third);
        clear_pending(&shared);
        assert_eq!(shared.pending_request_id.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn paused_seeks_show_last_frame_then_playback_continues() {
        let ffmpeg = crate::media::ffmpeg_bin_path();
        let avail = Command::new(ffmpeg).arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        if !avail {
            return; // no ffmpeg in this environment: skip rather than fail
        }
        let dir = std::env::temp_dir().join(format!("cc-player-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("synth.mp4");
        let gen = Command::new(ffmpeg)
            .args(["-y", "-f", "lavfi", "-i", "testsrc=duration=3:size=64x48:rate=10", "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv420p"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(gen.status.success(), "synthetic video generation failed");
        let info = crate::media::probe(path.to_str().unwrap()).unwrap();
        assert!(info.video_stream.is_some());
        assert!(info.duration_ticks > 0);

        let player = Player::new();
        player.open(path.to_string_lossy().to_string(), Arc::new(info.clone()), 0);
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_STOPPED));

        // First paused seek: 1 s. The first frame must be a NEW
        // publication, not the open-time bump. (Synchronous pending
        // allocation is covered deterministically by the pending-ID test;
        // an immediate check here races the reader clearing it.)
        let version_before_first = player.shared().frame_version.load(Ordering::Relaxed);
        player.seek(10_000_000);
        assert!(wait_until(|| {
            player.shared().position_ticks.load(Ordering::Relaxed) == 10_000_000
                && player.shared().frame_version.load(Ordering::Relaxed) > version_before_first
        }));
        assert!(wait_until(|| !player.position_pending()), "pending must clear on first frame");
        let first_frame = player.take_frame().unwrap();
        let first_bytes = (*first_frame.clone()).clone().into_raw();

        // Second paused seek supersedes the first: 2 s, different picture.
        let version_before_second = player.shared().frame_version.load(Ordering::Relaxed);
        player.seek(20_000_000);
        assert!(wait_until(|| {
            player.shared().position_ticks.load(Ordering::Relaxed) == 20_000_000
                && player.shared().frame_version.load(Ordering::Relaxed) > version_before_second
        }));
        assert!(wait_until(|| !player.position_pending()));
        let second_frame = player.take_frame().unwrap();
        assert_ne!(first_bytes, (*second_frame.clone()).clone().into_raw(), "paused seek must show the last target frame");

        // Playback from the seek position advances.
        player.play();
        assert!(wait_until(|| player.shared().position_ticks.load(Ordering::Relaxed) > 20_000_000 + 200_000));

        player.stop();
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_STOPPED));
        assert_eq!(player.shared().position_ticks.load(Ordering::Relaxed), 0);
        assert!(player.shared().frame.lock().map(|f| f.is_none()).unwrap_or(false));
        player.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_up_to_returns_partial_final_chunk() {
        let mut cursor = std::io::Cursor::new(vec![1u8, 2, 3]);
        let mut buf = vec![0u8; 10];
        assert_eq!(read_up_to(&mut cursor, &mut buf), 3);
        assert_eq!(buf[..3], [1, 2, 3]);
        assert_eq!(read_up_to(&mut cursor, &mut buf), 0);
    }

    #[test]
    fn open_and_failed_seek_clear_pending() {
        let info = Arc::new(crate::media::MediaInfo {
            duration_ticks: 30_000_000,
            ..Default::default()
        });
        let player = Player::new();
        // No immediate pending check: the controller clears this
        // no-video open synchronously on processing, so checking it
        // here races. Synchronous allocation is unit-tested separately;
        // eventual clear/status are still validated below.
        player.open("nope.mp4".to_string(), info.clone(), 0);
        assert!(wait_until(|| !player.position_pending()));
        assert_eq!(player.shared().status.load(Ordering::Relaxed), STATUS_STOPPED);

        // No video stream: spawn fails, pending must not stay latched.
        // Same synchronous-clear race as open: only eventual clear is
        // checked here.
        player.seek(10_000_000);
        assert!(wait_until(|| !player.position_pending()));
        assert_eq!(player.shared().status.load(Ordering::Relaxed), STATUS_STOPPED);
        player.shutdown();
    }

    #[test]
    fn playback_eof_transitions_to_paused_and_replays() {
        let ffmpeg = crate::media::ffmpeg_bin_path();
        let avail = Command::new(ffmpeg).arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        if !avail {
            return;
        }
        let dir = std::env::temp_dir().join(format!("cc-player-eof-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("short.mp4");
        let gen = Command::new(ffmpeg)
            .args(["-y", "-f", "lavfi", "-i", "testsrc=duration=1:size=64x48:rate=10", "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv420p"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(gen.status.success());
        let info = crate::media::probe(path.to_str().unwrap()).unwrap();
        let player = Player::new();
        player.open(path.to_string_lossy().to_string(), Arc::new(info), 0);
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_STOPPED));
        player.play();
        // EOF must notify the controller: status leaves PLAYING.
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_PAUSED), "EOF must transition status to paused");
        assert!(player.shared().position_ticks.load(Ordering::Relaxed) > 0);
        // Direct replay: no seek(0) — last frame timestamp is below
        // duration, so Play must restart from natural EOF tracking.
        player.play();
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_PLAYING));
        assert!(wait_until(|| player.shared().position_ticks.load(Ordering::Relaxed) > 200_000), "direct Play after EOF must replay from 0");
        player.stop();
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_STOPPED));
        player.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_seek_play_without_await_transfers_pending_and_pause_resolves_it() {
        let ffmpeg = crate::media::ffmpeg_bin_path();
        let avail = Command::new(ffmpeg).arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        if !avail {
            return;
        }
        let dir = std::env::temp_dir().join(format!("cc-player-noawait-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("synth.mp4");
        let gen = Command::new(ffmpeg)
            .args(["-y", "-f", "lavfi", "-i", "testsrc=duration=3:size=64x48:rate=10", "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv420p"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(gen.status.success());
        let info = crate::media::probe(path.to_str().unwrap()).unwrap();
        let player = Player::new();
        // No awaits between open/seek/play: Play must transfer the
        // processed seek request to its replacement reader.
        // No immediate pending check: the replacement reader can clear
        // it before this thread checks. Eventual clear/advance below
        // still validates the transfer.
        player.open(path.to_string_lossy().to_string(), Arc::new(info), 0);
        player.seek(10_000_000);
        player.play();
        assert!(wait_until(|| !player.position_pending() && player.shared().status.load(Ordering::Relaxed) == STATUS_PLAYING && player.shared().position_ticks.load(Ordering::Relaxed) > 10_000_000), "Play must transfer pending seek request and advance from its target");
        // Seek then Pause without await: Pause must resolve the
        // processed pending request, not leave it latched.
        // No immediate pending check: Pause clears the processed
        // request synchronously on processing, so checking here races.
        // Eventual clear/status below still validates resolution.
        player.seek(20_000_000);
        player.pause();
        assert!(wait_until(|| !player.position_pending() && player.shared().status.load(Ordering::Relaxed) == STATUS_PAUSED), "Pause must resolve the cancelled pending seek request");
        player.stop();
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_STOPPED));
        player.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_tail_drain_waits_and_cancel_aborts() {
        // Exercise the real queue without opening a physical audio device.
        let (sink, output) = rodio::Player::new();
        let shared = Arc::new(PlayerShared {
            status: AtomicU8::new(STATUS_STOPPED),
            position_ticks: AtomicI64::new(0),
            duration_ticks: AtomicI64::new(0),
            frame: Mutex::new(None),
            frame_counter: AtomicU64::new(0),
            hdr: AtomicBool::new(false),
            fps: AtomicI64::new(30_000),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            frame_version: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            pending_request_id: AtomicU64::new(0),
            pending_seq: AtomicU64::new(0),
            confirmed: AtomicU64::new(0),
        });
        let cancelled = AtomicBool::new(false);
        // 0.25 s of silence: drain must wait for it to play out.
        sink.append(SamplesBuffer::new(rodio::nz!(2), rodio::nz!(48000), vec![0.0f32; AUDIO_CHUNK_FRAMES * 2]));
        let start = Instant::now();
        let consumer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            // One more sample retires the chunk; the idle queue emits silence forever.
            output.take(AUDIO_CHUNK_FRAMES * 2 + 1).count()
        });
        drain_audio_tail(&sink, &shared, 1, &cancelled);
        assert!(start.elapsed() >= Duration::from_millis(200), "drain must wait for queued tail");
        assert_eq!(sink.len(), 0);
        consumer.join().unwrap();
        // Cancellation aborts the wait immediately, retaining the tail.
        sink.append(SamplesBuffer::new(rodio::nz!(2), rodio::nz!(48000), vec![0.0f32; AUDIO_CHUNK_FRAMES * 2]));
        cancelled.store(true, Ordering::Relaxed);
        let start = Instant::now();
        drain_audio_tail(&sink, &shared, 1, &cancelled);
        assert!(start.elapsed() < Duration::from_millis(200), "cancelled drain must return promptly");
        assert!(sink.len() > 0, "cancelled drain must leave queued tail untouched");
    }

    #[test]
    fn streaming_video_eof_does_not_cancel_audio() {
        // Regression: video completion used to kill the audio handle
        // unconditionally, discarding its queued tail at streaming EOF.
        assert!(!video_done_cancels_audio(false));
        assert!(video_done_cancels_audio(true));
    }

    #[test]
    fn audio_eof_replay_reaps_audio_and_replays_from_zero() {
        let ffmpeg = crate::media::ffmpeg_bin_path();
        let avail = Command::new(ffmpeg).arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        if !avail {
            return;
        }
        let dir = std::env::temp_dir().join(format!("cc-player-audio-eof-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio.mp4");
        let gen = Command::new(ffmpeg)
            .args(["-y", "-f", "lavfi", "-i", "testsrc=duration=1:size=64x48:rate=10", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(gen.status.success());
        let info = crate::media::probe(path.to_str().unwrap()).unwrap();
        assert!(info.video_stream.is_some());
        assert!(!info.audio_streams.is_empty(), "fixture must have an audio stream");
        let player = Player::new();
        player.open(path.to_string_lossy().to_string(), Arc::new(info), 0);
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_STOPPED));
        player.play();
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_PAUSED), "video EOF must transition status to paused");
        // Direct Play after EOF: hit_eof replay must restart from 0
        // (Play kills any still-draining audio handle, so no leak).
        player.play();
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_PLAYING));
        assert!(wait_until(|| player.shared().position_ticks.load(Ordering::Relaxed) > 200_000), "direct Play after audio EOF must replay from 0");
        player.stop();
        assert!(wait_until(|| player.shared().status.load(Ordering::Relaxed) == STATUS_STOPPED));
        player.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
