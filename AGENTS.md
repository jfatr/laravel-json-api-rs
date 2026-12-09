# Conventions for laravel-json-api

This crate is a package for [laravel-rust](https://docs.rs/laravel-rust). It follows the conventions of
Spatie's laravel-rust packages (`spatie-laravel-query-builder`, `spatie-laravel-permission`) and of the
framework itself. Review every change against these rules.

## Rust API

1. Follow the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/).
2. Every public type implements `Debug` (the `missing_debug_implementations` lint enforces it).
3. Every public item has documentation (`missing_docs`). A public function that returns `Result` documents its
   failures in an `# Errors` section (`clippy::missing_errors_doc`).
4. Expected failures return typed errors, never panic: a bad request is a `JsonApiError` with the right status
   and `source`, and a framework failure is a `laravel::Error`. A panic is acceptable only for a broken invariant
   of this crate, with `unreachable!` and the reason.
5. No `unsafe` (`unsafe_code = "forbid"`).
6. Builder methods that return `Self` and do nothing else are `#[must_use]`; a method that registers something as
   it runs (a route) is not.

## laravel-rust

7. Depend on `laravel-rust` with a caret requirement (`version = "0.3"`), never an exact pin (`=0.3.x`): an
   exact pin cannot be combined with applications on a newer patch.
8. Use the framework's public facade (`laravel::…`). A `#[doc(hidden)]` item (`__name`) is allowed only when no
   public API does the same thing generically; isolate it in one helper with a comment saying why.
9. Reuse what the framework already owns (validation through `Request::validate`, filling through `Fill`,
   pagination through the query paginator, errors through `laravel::Error` and `laravel::report`) instead of
   copying its checks.
10. Database work goes through the query builder with bound values; never build SQL from request text.

## JSON:API

11. The [JSON:API 1.0 specification](https://jsonapi.org/format/1.0/) is the contract: status codes, document
    members, `source.pointer` / `source.parameter`, and the `application/vnd.api+json` media type.
12. Behaviour follows `laravel-json-api/laravel` (and a fork of it) where the
    specification leaves a choice, unless the README says otherwise.
13. Every request-derived failure answers with a JSON:API error document, never a framework HTML or plain-JSON
    error.

## Tests and docs

14. A bug fix comes with a regression test. Integration tests run a real laravel-rust application on in-memory
    SQLite through the framework's test client (`tests/common`); the same tests run on PostgreSQL or MySQL when
    `POSTGRES_URL` or `MYSQL_URL` is set (`common::connection`, with the driver's feature and `--test-threads=1`).
15. A change to the public API updates the README example and the comparison table with the PHP package.
16. `Cargo.lock` stays committed, including for this library, so CI and advisory checks are reproducible.
17. `scripts/check` must pass: formatting, clippy with `-D warnings`, tests, doctests and docs with `-D warnings`.
