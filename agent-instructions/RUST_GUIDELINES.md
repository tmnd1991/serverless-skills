# Rust guidelines

Rules for writing and reviewing Rust in this repository.

## Structure and types

- Each Rust file must have fewer than 500 lines, excluding the `#[cfg(test)] mod tests` block. Import with `crate::` paths. Exception: `use super::*;` inside `mod tests`.
- Use edition 2024 on stable: `let ... else`, `if let` chains. Use `async fn` in traits unless the trait is used as `dyn`; then return a boxed future.
- Model the domain with types, not primitives. Wrap identifiers and validated values in newtypes (`struct SkillName(String)`) with a fallible constructor (`TryFrom` or `FromStr`). Create one type per meaning, even when the inner types are identical. Parse at the boundary; never re-validate inside.
- Use `serde_json::Value`, `HashMap<String, String>` and `dyn Any` only at untyped boundaries; convert to domain types immediately.
- Use `Option` only for a real absence; prefer explicit defaults when absence is unnecessary.
- Do not use tuples in signatures, fields or type aliases; use a named struct. Exceptions: temporary local destructuring (`let (head, tail) = s.split_at(n)`), trait-imposed signatures and iterator plumbing (`.enumerate()`, `.zip()`).
- Use enums for mutually exclusive alternatives. Avoid boolean flags, pairs of `Option`s, sentinel values (`0`, `""`) meaning "disabled" and runtime fallbacks.
- Match exhaustively on enums this crate owns: no `_ =>` arm and no `matches!` where a new variant must be handled. Wildcards are fine on foreign or `#[non_exhaustive]` enums; where clippy flags one, use `#[expect(clippy::wildcard_enum_match_arm, reason = "...")]`.
- If you add serde DTOs, use them only at system boundaries: `#[serde(deny_unknown_fields)]` on structs, internally tagged enums (`#[serde(tag = "type")]`) for discriminated unions. Internal types need no `Deserialize`.
- Keep visibility minimal: private by default, `pub(crate)` inside the crate, `pub` only for items used by `main.rs` or `tests/`. Document every `pub` item.
- Public signatures are contracts: changing them is a breaking change; preserve them during refactoring unless there is an explicit reason to change them.
- Express intent through names. Comments and doc comments explain why, not what.
- Immutable by default. Use `mut` and interior mutability (`Mutex`, atomics) only where state changes.
- Prefer `From`/`TryFrom` to `as`; `as` silently truncates, wraps or loses precision.
- `#[allow]` is forbidden, with no exceptions (`clippy::allow_attributes` denies it). When a lint exception is unavoidable, use `#[expect(lint, reason = "...")]` on the smallest item. The reason is mandatory. An unfulfilled expectation fails under `-D warnings`. Every exception is technical debt.
- If types need lifetimes on every signature, many generic parameters or `Arc<Mutex<_>>` everywhere, reconsider ownership. Types clarify the code; they do not replace tests.

## Errors

- Application glue returns `anyhow::Result` and adds context with `.context(...)` / `.with_context(|| ...)` at each layer that knows something the caller does not.
- Functions whose caller branches on the error (for example mapping it to a protocol code) return a concrete error type: a foreign one or a `thiserror` enum.
- Do not use `unwrap()` outside tests. Use `expect("<invariant>")` only where failure is a bug. Never panic on invalid external input.

## Configuration and dependencies

- Only `main.rs` reads environment variables, CLI arguments or config files. It builds the config structs and every long-lived resource (clients, sources, router), then passes them down.
- Config structs are plain data: constructors take them as arguments and never read the environment. Exception: AWS SDK credential and region resolution (`aws_config`), unless an `SdkConfig` is passed in.
- No global state: no `static`/`LazyLock`/`OnceLock` holding config, clients or caches. Allowed: `const` values and stateless `static` atomics such as ID counters.
- In tests, construct config literals with fake values and pass them in. Do not call `std::env::set_var` (it is `unsafe` in edition 2024 and races across test threads); give the loader its env source as a parameter instead.
- For configurable features, use an enum: `enum Metrics { Disabled, Enabled(MetricsConfig) }`. Required fields live only in the enabled variant. Access them by `match`/`let ... else`, not through an `enabled: bool`. With serde, do not put `deny_unknown_fields` on the disabled variant.
- Inject dependencies through parameters. Start with concrete types; add a trait only at a seam that needs a second implementation. Use `Arc<dyn Trait>` for long-lived objects stored in structs; use generics for short-lived parameters.
- No test seams in production code: no `#[cfg(test)]` branches, setters or field pokes. Make the dependency a parameter or a trait, then use a hand-written fake (no `mockall`).

## Logging

- Use `tracing`. Install the subscriber once in `main`; library code never configures logging. Filter with `RUST_LOG`; `main.rs` sets the default.
- Logs are JSON on stdout (HTTP transport). If a stdio transport is added, logs move to stderr. No `println!`/`eprintln!` for diagnostics.
- Log with structured fields and a constant message: `info!(skill = %name, count, "skills refreshed")`. Do not interpolate values into the message.
- Log errors on one line with the full context chain: `error!(error = %format!("{err:#}"), "refresh failed")`. Avoid `?err`: it prints a multi-line `Caused by:` block.
- If you use `#[instrument]`, add `skip_all` and list fields explicitly, so arguments (tokens, payloads) are never recorded by accident.
- Do not log tokens, secrets, credentials or personal data. Wrap secrets in a newtype whose `Debug` prints `[REDACTED]`; never derive `Debug` over a raw secret `String`.
- Field expressions are evaluated only when the level is enabled. For expensive work outside the macro, guard with `tracing::enabled!(Level::DEBUG)`.

## Enforcement

Prose rules drift; lints do not. `[lints]` in `Cargo.toml` (applies to lib, bin and tests) and `clippy.toml` enforce these rules. `scripts/check.sh` runs them.

Machine-enforced:

- No `unsafe` (`unsafe_code = "forbid"`).
- `pub` items have docs (`missing_docs`).
- No `#[allow]`; every `#[expect]` has a reason (`allow_attributes`, `allow_attributes_without_reason`).
- No `unwrap()` or `panic!` outside tests (`unwrap_used`, `panic`).
- No `dbg!`, `println!` or `eprintln!` (`dbg_macro`, `print_stdout`, `print_stderr`).
- No `as` casts (`as_conversions`).
- Most `_ =>` arms that hide enum variants (`wildcard_enum_match_arm`). It also fires on foreign enums, and it does not catch every wildcard: the "own enums" scope is review-only.
- No `std::env::set_var` or `std::env::remove_var` (`disallowed_methods`).
- No `LazyLock` or `OnceLock` (`disallowed_types`).

Review-only: file length, newtypes, no tuples, enums over flags, `matches!` on own enums, serde at boundaries, minimal visibility, error types, config read only in `main.rs`, no test seams, structured log fields, `#[instrument(skip_all)]` and secret redaction.
