# `env/shiina-aarch64-alpine-musl` — Environment Branch (READ FIRST)

> **This branch exists for exactly one kind of device/environment, and no other.**
> **Do NOT merge this branch into `main` or into any other branch. Ever.**
> Changes from `main` and from other branches MAY be brought **into** this
> branch (merge / rebase / cherry-pick in that direction only).

If you are working on anything other than the exact environment described
below, stop. Do not use this branch as a base for normal development, do not
open a pull request from it to `main` (or to any other branch), and do not
cherry-pick commits from it into `main` (or anywhere else). Work on `main`
or on your own feature branch instead, and bring your finished changes **in**
here if this environment needs them.

---

## 1. Branch rules (non-negotiable)

### Allowed — direction is INTO this branch only

- Merge `origin/main` into this branch: `git merge origin/main`
- Merge any other branch into this branch: `git merge origin/<other-branch>`
- Cherry-pick individual commits from `main` or any other branch into this
  branch: `git cherry-pick <sha>`
- Rebase **this** branch onto `main` / another branch (rewrites this branch
  only; nobody else's history changes)
- Add, change, or remove environment-specific code, build scripts, CI jobs,
  dependencies, patches, and documentation **on this branch only**

### Forbidden — never do these with this branch

- ❌ Merge this branch into `main`
- ❌ Merge this branch into any other branch
- ❌ Open a pull request from this branch to `main` or to any other branch
- ❌ Cherry-pick commits from this branch into `main` or any other branch
- ❌ Fast-forward `main` (or any other branch) to this branch's commits
- ❌ Rebase `main` (or any other branch) onto this branch
- ❌ Delete the divergent environment commits from this branch just to make
  it "mergeable" — divergence from `main` is expected and permanent

### When inbound changes conflict with environment adaptations

Resolve the conflict **here, on this branch**, in favour of making the code
work in this exact environment. Do not "fix" the conflict by pushing the
adaptation back to `main` or another branch. If an upstream change genuinely
cannot coexist with this environment, adapt it on this branch (conditional
compilation, an `aarch64`/`musl`-gated code path, a local patch, a different
dependency version, etc.) and document why in the commit/this file.

### Why the one-way rule exists

This branch will intentionally contain changes that are correct **only** for
the device below — musl-only linkage, aarch64-only build steps, Alpine/musl
workarounds, possibly removed/replaced glibc- or x86_64-specific code, sandbox
assumptions, and pinned toolchains. Those changes are wrong (or meaningless)
on `main` and on normal desktop/server Linux. Merging them outward would
pollute `main` with single-device hacks; keeping them isolated here lets this
device track upstream using the changes, without ever contaminating upstream.

This is a **long-lived, permanently divergent environment branch**. It is not
a feature branch awaiting merge, and it must never be treated as one.

---

## 2. The exact device / environment this branch is for

This branch applies **only** to a device/environment matching all of the
following. It is not a generic "ARM", "Linux", "Alpine", or "mobile" branch.

| Item | Exact value (as observed on the target device) |
|---|---|
| Host | Android phone, running the **Shiina** app; work happens in Shiina's Linux sandbox (PRoot-style rootfs on the phone) |
| CPU architecture | **aarch64** (`uname -m` → `aarch64`) — 64-bit ARM only |
| OS | **Alpine Linux v3.22.7** (`PRETTY_NAME="Alpine Linux v3.22"`, `ID=alpine`) |
| C library | **musl libc 1.2.5** (`ldd --version` → `musl libc (aarch64) Version 1.2.5`) — **not glibc** |
| Kernel (reported in sandbox) | `Linux localhost 4.14.116 #1 SMP PREEMPT Tue Feb 27 21:10:57 CST 2024 aarch64` |
| Shell/tooling | Alpine `/bin/sh`, `apk` package manager (not apt/dpkg), GNU-style coreutils as provided by Alpine/BusyBox |
| Repo this was created from | `daryllvelonio2-bit/luna-`, cloned at `/workspace/luna-` |
| Branch base | `main` at commit `c09111a` ("style: rustfmt batch-3 hunks") |

### Environments this branch is explicitly NOT for

- ❌ x86_64 (Intel/AMD 64-bit) machines of any kind
- ❌ glibc-based Linux (Debian, Ubuntu, Fedora, Arch, …) — on any architecture
- ❌ aarch64 glibc Linux (e.g. Raspberry Pi OS, Debian arm64) — architecture
  alone is not enough; the musl/Alpine part is required
- ❌ ARM 32-bit (`armv7`, `arm`) — 32-bit ARM is a different target entirely
- ❌ macOS, Windows, or any non-Linux OS
- ❌ GitHub Actions' standard `ubuntu-latest` (x86_64/glibc) runners, except
  where a CI job is explicitly cross-compiling/checking **for** the target
  below

### Target triple

The Rust target for this environment is:

```
aarch64-unknown-linux-musl
```

Not `aarch64-unknown-linux-gnu`, not `x86_64-unknown-linux-musl`, and not
`x86_64-unknown-linux-gnu` (which is what `main`'s current Linux builds
produce).

---

## 3. Why this branch had to be created (observed failure on `main`)

Installing the latest `main` build (`0.3.0 (c09111a9)`, CI run #673,
artifact `17474154400`, binary installed to `~/.local/bin/luna`) produced an
**x86_64/glibc** binary. On this device it cannot execute at all:

- Machine: `aarch64` + musl ⇒ an x86_64 binary has the wrong CPU architecture
  **and** the wrong C library; there is no binfmt/loader path that saves it.
- `luna --version` on this device → exit code **127** ("not found" / cannot
  execute — no compatible interpreter/loader for the foreign-arch glibc binary).

So `main`'s shipped Linux binary is unusable here by construction, not by a
small bug. Making Luna actually run on this device requires a native
`aarch64-unknown-linux-musl` build plus whatever source/dependency/linkage
adjustments musl-on-aarch64-in-a-phone-sandbox needs. That work belongs here,
isolated, per the rules in §1 — never on `main`.

There was also no pre-built "VR" build in the repo at creation time; the
`main` CI build was the closest available artifact, and it is the wrong
architecture/libc for this device. Any future device-specific build steps go
on this branch.

---

## 4. What may differ on this branch (expected divergence)

Expect, and accept, differences from `main` in any of these areas. None of
them are bugs to be "cleaned up" by merging outward:

- **Build/CI**: jobs or steps that build/check `aarch64-unknown-linux-musl`,
  Alpine-based containers/images, cross-compilation setup, musl linker
  configuration, static-vs-dynamic linking choices for musl.
- **Dependencies**: versions/features pinned or swapped because the upstream
  version does not build or run under musl/aarch64 (e.g. crates that assume
  glibc, `dlopen` behaviour differences, vendored C code that needs musl
  patches).
- **Source code**: `#[cfg(target_arch = "aarch64")]` /
  `#[cfg(target_env = "musl")]` gated code, sandbox-aware path handling,
  `/workspace`-style layout assumptions, anything that assumes the Shiina
  sandbox layout rather than a normal home directory.
- **Toolchain**: Rust version/components or flags chosen for what actually
  installs and runs via `apk`/rustup in this sandbox.
- **Documentation**: this file, and device notes that would be noise on `main`.

### Keeping `main` changes flowing in

```sh
git fetch origin
git checkout env/shiina-aarch64-alpine-musl
git merge origin/main            # or: git merge origin/<other-branch>
# resolve conflicts HERE, favouring this environment (see §1)
cargo build --release --target aarch64-unknown-linux-musl   # when tooling exists in-sandbox
```

If a merge from `main` is too large/conflicted, cherry-pick the needed
commits one at a time instead — still only in the INTO-this-branch direction.

---

## 5. Created

- Branch: `env/shiina-aarch64-alpine-musl`, created from `main` (`c09111a`)
  on 2026-12-22, for the Shiina Android-phone sandbox described in §2.
- No code changes were made by the act of creating this branch; it starts as
  an exact copy of `main` at `c09111a` plus this documentation, and diverges
  only as this environment requires.

**Reminder: do not merge this branch into `main` or any other branch.
Bring other branches' changes into this branch instead.**
