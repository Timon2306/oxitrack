# Contributing to Oxitrack

Contributions, bug reports, and feature ideas are welcome!

## Development

Oxitrack is built with Rust (2024 edition), `grammers` (MTProto), `rusqlite`, and `Slint 1.18`.

1. Fork the repository and create a branch from `main`.
2. Make sure any new UI strings use `@tr("...")` in `ui/app.slint` or `tr("...")` / `tr_fmt!("...")` in Rust and add matching translations in `translations/ru/LC_MESSAGES/oxitrack.po` and `translations/uk/LC_MESSAGES/oxitrack.po`.
3. Run tests before opening a pull request:
   ```bash
   cargo test
   ```
4. Keep changes focused and preserve user privacy/security guarantees (no bundled API keys, local storage only).
