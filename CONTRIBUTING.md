# contributing to capscr

## what we accept

- bug fixes with a reproduction (manual steps or a failing test).
- performance improvements with a before/after measurement (RAM, CPU, latency, binary size).
- plugin host and marketplace work. see [`docs/plugin-runtime.md`](docs/plugin-runtime.md) and [`docs/marketplace.md`](docs/marketplace.md).
- upload destinations beyond imgur, custom http, sftp and s3, built in or as a plugin. one destination per PR.
- docs, screenshots and demo gifs.

## what we'll usually decline

- big new dependencies, since they grow the binary.
- features that would work as a plugin, such as "auto-OCR every capture".
- code style refactors that don't change behaviour. land them with a feature change, not on their own.
- migrations to other languages, build systems, or frontend frameworks. solid + ceri is what we have.

## dev loop

```bash
# Rust, same as CI
cargo check --bin capscr           # type-check (fast)
cargo clippy --bin capscr --all-targets --locked -- -D warnings
cargo clippy --bin capscr --locked --no-default-features -- -D warnings
cargo test --bin capscr --all-targets --locked
cargo audit

# frontend
npm --prefix frontend ci
npm --prefix frontend run build    # tsc --noEmit && vite build
npm --prefix frontend test         # vitest

# dev run: a debug build loads the pages from the vite dev server
npm --prefix frontend run dev
cargo run

# release build, with the pages compiled in
npm --prefix frontend run build
cargo build --release
```

## commits + PRs

- commit messages: lowercase, present tense, one line. version bumps prefix with the new version, e.g. `0.3.20: event-driven hotkeys, cached selector back buffer`.
- branches: `feature/<thing>`, `fix/<thing>`, `docs/<thing>`. nothing checks the names, but don't push directly to `master`.
- PRs: link the issue if one exists. include screenshots for UI changes. say what you tested.

## style

- rust: rustfmt defaults. clippy-clean (`-D warnings`).
- typescript: tsc strict. there is no eslint config, so match the surrounding code.
- comments: lowercase, no full stop at the end, and only where the reason for the code isn't obvious. don't restate what it does.

```rust
// kept here so older 0.3.0 configs don't fail to deserialize
```

not

```rust
// This is the FTP target struct.
```

## scope of the project

capscr is a screen-capture tool with HDR support. it does not aim to be:

- a video editor
- a streaming tool
- a screen-share / RTC app
- a general image annotator (the editor is for capture markup, not full bitmap edits)

if your contribution starts looking like one of those, file an issue first so we can talk scope.

## getting help

- bugs / feature requests: open an issue with the templates in [`.github/ISSUE_TEMPLATE/`](.github/ISSUE_TEMPLATE/).
- security: see [`SECURITY.md`](SECURITY.md). don't file public issues for exploitable bugs.

## licensing

by submitting a PR you agree your contribution is licensed under the same MIT terms as the rest of the repo. see [`LICENSE`](LICENSE).
