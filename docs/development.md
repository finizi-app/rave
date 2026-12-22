# Development

## Dev container

With Docker and a [Dev Containers](https://containers.dev/) client installed, open the repository
in the container (in VS Code: **Dev Containers: Reopen in Container**). The first build installs
Rust stable with clippy, Node.js 24, Bun and the native libraries used by the backend. It also
starts Dovecot (IMAP, LMTP and ManageSieve) and the selected services on a private
Compose network. Once the container starts, it installs the frontend packages and fetches the
Rust crates. Ports 3000 and 3001 are forwarded for the frontend and backend development servers.
The host's Docker daemon is also available for image and deployment work.
Named volumes retain `frontend/node_modules`,
`backend/target`, Rave's development data and the local mailbox across container rebuilds.

Choose optional services in the `dockerComposeFile` list in
[`.devcontainer/devcontainer.json`](../.devcontainer/devcontainer.json). Keep `compose.yml`
first, then add or remove the file and run **Dev Containers: Rebuild Container**.

| File | Service | Selected |
|---|---|---|
| `compose.chat.yml` | Private Matrix server and the Rust `matrix` feature | No |

The container limits Cargo to four parallel jobs and uses mold for linking. Terminal builds
omit debug information in the dev and test profiles to save memory and disk space. For tighter
memory limits, try `CARGO_BUILD_JOBS=2 cargo test` in `backend/`.

Rust Analyzer runs `cargo check` with the default features in a separate target directory.
This avoids waiting on terminal builds but uses extra disk space. For chat work, set
`rust-analyzer.cargo.features` to `["matrix"]` in VS Code and run targeted tests with
`cargo test --features matrix chat::` in `backend/`.

Start the two development servers in separate terminals:

```bash
cd backend && cargo run --features "$RAVE_FEATURES" --bin rav-email-server
cd frontend && bun run dev
```

Open `http://localhost:3000` and sign in as `alice@example.com` with password
`rave-development`. This development-only account and Dovecot are reachable only inside the
Compose network. The frontend proxies API and WebSocket requests to the backend on port 3001.

To try [chat](chat.md), add `compose.chat.yml` and rebuild the container, then open **Settings → Chat** and enable the internal account.
The dev container runs Matrix without federation or third-party bridges. Its database and
registration secrets persist in Compose volumes.

The Android app still needs a host or separate container with JDK 17 and Android SDK platform 36;
see [`android/README.md`](../android/README.md).

### Debugging in VS Code

Open the repository root and keep `bun run dev` running in `frontend/`. Select a configuration
in **Run and Debug** and press **F5**. The browser configurations require Chrome on the host.
The dev container installs CodeLLDB for Rust debugging. F5 builds the backend with full debug
information so you can inspect variables. Switching between F5 and terminal builds can trigger
a rebuild because the debug settings differ.

| Configuration | What to do with the backend |
|---|---|
| Rave frontend (Chrome) | Keep the backend running. VS Code opens Chrome at `/mail`. |
| Rave backend (Rust) | Stop any server on port 3001. VS Code builds and launches the backend. |
| Rave both | Stop any server on port 3001. VS Code launches the backend and Chrome together. |

## Build and test

See the [Rave architecture overview](architecture.md) for the system diagram, mail flow and deployment layouts.

```bash
cd frontend && bun install && bun run build      # or: bun run dev (hot reload)
cd backend && cargo build --release
STATIC_DIR=../frontend/out IMAP_HOST=mail.example.com SMTP_HOST=mail.example.com \
  ./target/release/rav-email-server

cd frontend && bunx vitest run && bun run lint   # tests and lint
cd backend && cargo test && cargo clippy -- -D warnings
```

Rust (Axum, Tokio, async-imap, Lettre, Tantivy, SQLite) behind a Next.js 16 / React 19 frontend;
one binary serves both. Contributions are welcome: fork, branch, and open a pull request against
`develop` (the next release is built there; `main` holds what is released). For anything larger than a fix, a short post in
[Discussions](https://github.com/henrikekblad/rave/discussions) (Ideas) first lets us agree on the
approach before you spend a day on it.

Using an AI assistant is fine; you own and have tested what you send. Leave tool attribution out
of commits and pull requests: no `Co-Authored-By:` trailers for AI tools and no "Generated with …"
lines. Commit messages say what changed and why, in English.

The Android app lives in [`android/`](../android/README.md) (Kotlin, built with Gradle); its
server side is described in [android.md](android.md). Translations: [translating.md](translating.md).

## Built-in OCR (cargo feature `ocr`)

The OCR worker's Tesseract is behind the cargo feature `ocr` (on in the Dockerfile, so in the
image and the release tarballs). Without it everything else builds and runs as before, and the
OCR's decoders (images, PDF pages, CCITT, JBIG2) and the worker protocol are still tested. With
it, the build needs Leptonica and Tesseract as static libraries and libclang (for the bindings):

```bash
scripts/build-tesseract.sh "$HOME/.local/rave-ocr"          # cmake, ninja, a C++ compiler; ~1 min
scripts/fetch-tessdata.sh "$HOME/.local/rave-ocr/tessdata" swe eng
cd backend
PKG_CONFIG_PATH=$HOME/.local/rave-ocr/lib/pkgconfig cargo build --features ocr
OCR_TESSDATA=$HOME/.local/rave-ocr/tessdata PKG_CONFIG_PATH=$HOME/.local/rave-ocr/lib/pkgconfig \
  cargo test --features ocr ocr::            # real Tesseract on testdata/ocr, every input form
```

`rav-email-server ocr-worker --kind image|pdf --tessdata DIR --langs swe+eng < file` prints what
the server would index for a file.

## craft-libs readers and the corpus check

The `.xlsb` reader and the second try at `.doc`/`.ppt` files come from
[craft-libs](https://github.com/storytold/craft-libs) (`backend/src/search/builtin/craft.rs`),
which is not on crates.io: `backend/Cargo.toml` pins it by `rev`. Bump the `rev` on purpose (once
per release cycle at most) and check it against a corpus of old Office files first: upstream
moves fast, and its document models are an editor's, not a stable reading API.

The hidden `text-probe` command reads files in this process, without the worker's limits (for
checks only):

```bash
# One file: its text on stdout, {"ms","rss_kb","status"} on stderr.
#   own: Rave's own reader; craft: the craft-libs reader alone;
#   full: what Rave does (its reader, then craft-libs for a doc/ppt it gives up on).
rav-email-server text-probe full doc old-letter.doc
# Random mutations of a set of files: a summary and any panics on stdout.
rav-email-server text-probe fuzz craft xlsb 5000 42 corpus/*.xlsb
```

Run every file of a corpus (Apache POI's `test-data` has hundreds of doc, ppt, xls and xlsb files;
keep it out of the repository) through `own` and `full` before and after a bump, compare the
word recall against a reference extractor, and run `fuzz` on the craft readers: no panics, and
no file much slower than before. `backend/testdata/extract/make-binary-fixtures.py` writes the
small `sample.xlsb` and `word95.doc` the unit tests use.

## Building on modest hardware

The Rust build is heavy, and the chat code (the cargo feature `matrix`, the Matrix SDK) roughly
doubles its time and memory. On a 16 GB machine or in a small sandbox:

- **Build without chat when you can.** Plain `cargo build` / `cargo test` leave the Matrix SDK
  out; you need `--features matrix` only for `backend/src/matrix` and the chat routes. Pull
  requests are built and tested with chat in CI anyway.
- **Debug info:** debug and test builds already keep only line tables (`[profile.dev]` in
  `backend/Cargo.toml`); `CARGO_PROFILE_DEV_DEBUG=0` drops them too.
- **Fewer parallel jobs:** `CARGO_BUILD_JOBS=4` (or 2) stops the build from swapping, which is
  what makes the machine unusable.
- **A faster linker:** with [mold](https://github.com/rui314/mold) installed,
  `RUSTFLAGS="-C link-arg=-fuse-ld=mold"` (or `lld`) shortens every link.
- **[sccache](https://github.com/mozilla/sccache)** (`RUSTC_WRAPPER=sccache`) keeps compiled
  dependencies between fresh sandboxes.
- **Only the tests you touch:** `cargo test chat::` or `cargo test --features matrix matrix::`
  instead of the whole suite (over 2,000 tests).
- **VS Code / rust-analyzer:** copy [`contrib/vscode/settings.json`](../contrib/vscode/settings.json)
  to `.vscode/settings.json`: no chat features unless you need them, `cargo check` instead of
  clippy on save, and a target directory of its own so it doesn't rebuild after every terminal
  build.

## Release artifacts

A release is built once, on develop, and then promoted. The release commit ("Release X.Y.Z",
version edits by `scripts/release.sh bump X.Y.Z`) is pushed to develop (a patch release to
`release/X.Y`, [below](#patch-releases-from-releasexy)), where
[CI](../.github/workflows/ci.yml) tests it and pushes its images as a release candidate
(`ghcr.io/henrikekblad/rave:candidate-<sha>`, the same for `rave-office` and `rave-aio`, the AIO
image tested by `deploy/aio/test.sh`) and keeps its release tarballs. Every push to develop also
updates `:edge`. The version tag (`vX.Y.Z`, matching `backend/Cargo.toml`) on that commit then
compiles nothing: [release.yml](../.github/workflows/release.yml) checks the candidate's green run
and gives its images the release tags (`X.Y.Z`, `X.Y`, `latest`) and makes the GitHub Release
with tarballs for installing without Docker:

```
https://github.com/henrikekblad/rave/releases/download/vX.Y.Z/rave_X.Y.Z_linux_amd64.tar.gz
https://github.com/henrikekblad/rave/releases/download/vX.Y.Z/rave_X.Y.Z_linux_arm64.tar.gz
https://github.com/henrikekblad/rave/releases/download/vX.Y.Z/SHA256SUMS
```

Each holds one directory:

```
rave-X.Y.Z/bin/rav-email-server     the server
rave-X.Y.Z/share/rave/web/          the web app (STATIC_DIR)
rave-X.Y.Z/README-INSTALL.txt       requirements, layout and a minimal run command
rave-X.Y.Z/VERSION                  version=, commit=, target=
rave-X.Y.Z/LICENSE
```

Migrations are compiled into the binary. The server needs glibc 2.36 or newer (Debian 12 and
13, Ubuntu 22.04+), `libssl.so.3` and CA certificates, and is configured like the image
([configuration.md](configuration.md)); outside Docker set at least `STATIC_DIR` (to
`share/rave/web`) and `DATA_DIR` (the default `/data` is the image's volume). The web app is built
for the site root, as in the image.

The binary and web app are the image's own: each architecture's `docker` job builds the image on
a native runner, exports the `release-artifacts` stage of the [Dockerfile](../Dockerfile) (from
the same build cache, so nothing is compiled twice; Debian bookworm's glibc), packs it with
[`scripts/package-release.sh`](../scripts/package-release.sh) (sorted entries, mtimes from the
commit, root owners), checks that it needs no glibc newer than 2.36 and that the unpacked server
answers `/api/health`. The `release` job then writes `SHA256SUMS`, a build provenance attestation
(`gh attestation verify rave_X.Y.Z_linux_amd64.tar.gz -R henrikekblad/rave`) and uploads both
to the release.

To build one locally:

```bash
docker buildx build --target release-artifacts -o type=local,dest=dist/artifacts .
scripts/package-release.sh --bin dist/artifacts/bin/rav-email-server --web dist/artifacts/web \
  --arch amd64 --out dist
```

(or `--bin backend/target/release/rav-email-server --web frontend/out` after a local build,
which then needs the build host's glibc).

### Patch releases from release/X.Y

When develop already holds the next minor, a patch release (X.Y.Z with Z > 0) comes from a branch
`release/X.Y`, which CI treats like develop for candidates (it never moves `:edge`):

1. Branch from the last release tag of that minor: `git switch -c release/X.Y vX.Y.0` (or reuse
   `release/X.Y` from an earlier patch).
2. Cherry-pick or merge the fixes, with their CHANGELOG lines.
3. `scripts/release.sh bump X.Y.Z`, commit the result as "Release X.Y.Z" and push it to
   `release/X.Y`; its CI run is the release candidate.
4. Once CI is green, tag that commit `vX.Y.Z` and push the tag. release.yml finds the candidate on
   `release/X.Y` and gives the images `X.Y.Z` and `X.Y` (`latest` only if it is the newest
   release).
5. Merge `release/X.Y` back into develop, so the fixes and the CHANGELOG section are there too.
   `main` moves on with develop's next release.
