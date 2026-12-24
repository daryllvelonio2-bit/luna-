> ⚠️ **ENVIRONMENT BRANCH — `env/shiina-aarch64-alpine-musl` ONLY**
> This branch is for exactly one device/environment: **aarch64 + Alpine Linux v3.22.7 + musl libc 1.2.5** (Shiina Android-phone sandbox, target `aarch64-unknown-linux-musl`). See [`docs/ENV_SHIINA_AARCH64_ALPINE_MUSL.md`](docs/ENV_SHIINA_AARCH64_ALPINE_MUSL.md).
> **Do NOT merge this branch into `main` or any other branch, and do not open a PR from it.** Changes from `main`/other branches may be brought **into** this branch only.

# Agent Guidelines (`agents.md`)

## Working style

- Build and test online in CI, not with heavy local builds.
- Plain, direct explanations.
- Reuse existing patterns and components; do not invent new ones.
- Small tasks directly; large or parallel work delegated.
- Use the branch matching the purpose; commit, push, and merge to main when checks pass; never leave recent work uncommitted unless told.

## 1. Core principles

- **Separate presentation from logic.** User-visible text, labels, and formatting belong in the presentation layer or configuration, never in core/library code. Core code decides what happens; presentation decides how it looks. Library code must not print UI output or emit styling escapes — use logging/tracing for instrumentation.
- **Hardcode only protocol or structural constants.** Everything else resolves from configuration with documented defaults.
- **No magic numbers.** A bare number in logic must be a named constant explaining why, or a configurable field. This covers timeouts, retries, buffer sizes, and thresholds.
- **Use the centralized theme.** All UI colors, backgrounds, borders, and accents resolve through the shared theme/mode. Never hardcode colors or styling escapes inside views or widgets.

## 2. Code and structure

- **Keep files focused.** Decompose large files into focused topical submodules behind a clean facade instead of letting one file grow without bound.
- **Prefer idiomatic dispatch.** Use match/switch or dispatch tables over long if/else ladders when branching across many variants.
- **No speculative abstraction.** No single-implementation abstractions, no-op wrappers, unused re-exports, or flags nobody sets.
- **Fail closed and propagate errors.** Do not panic or force-unwrap fallible operations (I/O, network, database, parsing) in library code; return/propagate the error. Do not swallow errors unless failure is documented as harmless.
- **Resolve paths from configuration.** Never hardcode home-directory or project-specific path strings.
- **Comments keep the why.** Document intent and invariants; delete comments that merely restate the code.

## 3. Verification

- **Reproduce before patching.** Identify the exact file and behavior, verify against current behavior, and write or run targeted tests.
- **Behavior contracts over snapshots.** Tests assert invariants and contracts, not brittle text snapshots.
- **Stay targeted.** Run the checks and tests affected by the change; avoid full-suite local runs when a targeted run covers the change. Be mindful of rebuild scope, parallelism, and disk use from build artifacts.
- **Never push unverified or half-finished work.**

## 4. Git and releases

- **Build artifacts never enter git.** Generated outputs are not sources; keep them untracked.
- **Bump versions per release.** Follow the project's versioning scheme on every release and keep every version location in sync.
