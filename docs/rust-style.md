# Rust style

The conventions for this crate that no tool checks. Formatting and lints are
already enforced, so this page does not repeat them:

- `rustfmt` with its defaults, which are the
  [Rust Style Guide](https://doc.rust-lang.org/style-guide/). There is no
  `rustfmt.toml`: the import grouping options (`group_imports`,
  `imports_granularity`) need nightly rustfmt, and the toolchain is pinned to
  stable.
- `clippy::pedantic` plus the lints in `Cargo.toml`, denied by CI's
  `-D warnings` on host and wasm32.

The rest follows the
[Apollo Rust best practices](https://github.com/apollographql/rust-best-practices),
cut down to what applies to a library that runs in one Durable Object.

## Lints

- Fix the code first. When a lint is wrong for one item, silence it there
  with `#[expect(clippy::name, reason = "...")]`, never `#[allow]` (an
  `expect` warns once the lint stops firing) and never crate-wide.
- A lint that fires differently for the lib and the lib-test build is fixed
  in code, not with `#[expect]`, which would be unfulfilled in one of them.

## Ownership

- Borrow before cloning. Take `&str`, `&[T]` and `&T` rather than `String`,
  `Vec<T>` or `&Vec<T>`; take ownership only when the function stores or
  consumes the value.
- Clone when an API needs an owned value, not to get past the borrow
  checker. In iterator chains, put `.cloned()` or `.copied()` at the end
  rather than cloning inside a `map`.

## Option and Result

- `let ... else { return ... };` when the other case just leaves the
  function; `?` to pass an error up; `match` when both cases carry work.
- Use the lazy variants (`ok_or_else`, `unwrap_or_else`, `map_or_else`)
  when the fallback allocates or formats, and `unwrap_or_default` instead of
  `unwrap_or(Vec::new())`.
- Log with `inspect_err` and convert with `map_err`, before the `?`.
- No `unwrap`, `expect` or indexing that can panic outside tests (see
  "Panic = Abort" in `AGENTS.md`).
- Errors are `thiserror` enums (`src/nostr/error.rs`, `src/auth.rs`). What a
  client sees stays generic; the detail goes to the log.

## Numbers and bytes

- Narrow with `try_from`, never `as`: a value that does not fit is an error
  or is dropped, not truncated into a different value.
- Convert untrusted bytes with `try_into::<[u8; N]>()`, never
  `copy_from_slice`, which panics on a length mismatch.

## Iteration

- A `for` loop when the body has side effects or leaves early; an iterator
  chain when it transforms or filters values.
- Do not `collect` only to iterate, count or check emptiness again.
- `iter()` unless the loop consumes the collection.

## Functions and types

- Extract a function when its name says something the code does not, or when
  the same decision appears a third time. Duplicated text that encodes
  different decisions stays duplicated.
- No `bool` parameters that switch behaviour; use two functions or a
  two-variant enum.
- Generics first (`WalletRegistry<S: Storage>`); `dyn Trait` only where
  different types must share one collection or the type is not known at
  compile time.
- No abstraction for a case that does not exist yet.

## Comments and docs

- Comments say why: a constraint, a trade-off, an ordering that matters. If
  a comment explains what the code does, rename or extract instead.
- Write them as sentences, on their own line.
- `///` on items, with `# Errors` on functions that return `Result` (the
  `missing_errors_doc` lint checks this).
- Rationale longer than a few lines belongs in `docs/design/` or an ADR in
  `docs/adr/`, with the code pointing to it.
- No bare `TODO`: open an issue and reference it, e.g. `// See #123`.

## Tests

The layout and helpers are in "Testing Conventions" in `AGENTS.md`. For the
test code itself:

- One behaviour per test, named as a sentence after the `test_` prefix.
- `assert_eq!` rather than `assert!(a == b)` or `assert!(x.is_empty())`, so
  a failure prints the values.
- Share setup through helpers; keep each test's action and assertion inline.
