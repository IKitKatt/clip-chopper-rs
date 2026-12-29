# Contributing to ClipChopper RS

**Open pull requests against `dev`.** GitHub defaults to `main`, so check the base branch before submitting. This applies to code, documentation, CI and dependency updates.

## Submit a change

1. Start a branch from the latest `dev`:

   ```sh
   git fetch origin
   git switch -c fix/short-description origin/dev
   ```

   If you work from a fork, use the upstream repository's `dev` as your starting point.
2. Keep the change focused. For code changes, follow the [Windows build instructions](README.md#build-from-source) and run `cargo test --locked -- --test-threads=1`. Include `Cargo.lock` when updating Rust dependencies.
3. Set **base: `dev`** in the PR. Describe what changed and how you tested it. For UI changes, include a screenshot or steps to reproduce the issue.
4. Wait for Windows CI to pass before merging into `dev`.

## Dependencies

Dependabot targets `dev` for scheduled Cargo and GitHub Actions updates. GitHub opens security updates against the default branch. If a security PR targets `main`, change its base to `dev` and rerun CI. If it cannot be retargeted, apply the fix in a new PR against `dev` and link the original.

## Releases

Only release PRs go from `dev` to `main`. Update the version in `dev`, merge the release PR after CI passes, then tag the merged `main` commit as `vX.Y.Z`. The tag must match `Cargo.toml`. GitHub Actions creates a draft; verify the installer, portable archive and checksums before publishing.
