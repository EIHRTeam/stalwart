# Repository Guidelines

This is a [fork](https://github.com/EIHRTeam/stalwart) of the upstream [Stalwart](https://github.com/stalwartlabs/stalwart) project with several custom patchs. Changes in this repository are not intended to be merged into the original Stalwart project.

## Project structure

Stalwart is a Rust workspace. The `stalwart` binary starts in `crates/main/src/main.rs`.
For IMAP changes, edit wire parsing in `crates/imap-proto/` and command handling in `crates/imap/`.
SMTP and JMAP follow the same split. Shared types live in `crates/types/` and storage backends in
`crates/store/`. The HTTP API specification is in `api/v1/openapi.yml`. Look in `resources/` for
schemas, locales, and HTML templates, and in `img/` for README artwork.

## Build and run

Run these commands from the repository root.

- `cargo build --locked -p stalwart` builds the server with its default features.
- `cargo run -p stalwart -- --config /path/to/config.json` starts it with your local configuration.
- `cargo clippy -p imap-proto` lints the IMAP parser. Substitute the package you changed.

## Coding style

Follow `.editorconfig` for four-space indentation, LF line endings, and a 100-column limit.
Use `snake_case` for Rust functions and modules, `UpperCamelCase` for types, and
`SCREAMING_SNAKE_CASE` for constants. Check formatting with `cargo fmt --all -- --check`.

## Testing

`cargo test -p smtp-proto` runs the Cargo test targets available in a standalone checkout.
To include the gated SMTP unit tests, place the companion `stalwart-tests/` tree beside this
repository and run `RUSTFLAGS="--cfg stalwart_tests" cargo test -p smtp-proto`. Follow each
module’s `#[path]` when adding a regression test. For example, address parsing cases live in
`../stalwart-tests/unit/smtp-proto/src/address/tests.rs`.

## Commits and contributions

Write commit messages using the Conventional Commits format.

