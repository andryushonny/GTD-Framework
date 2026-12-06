# Contributing

Bug reports and pull requests are welcome.

- Keep it simple: the bot must stay fast, small and boring-reliable. New buttons
  need a very good reason.
- Before a pull request: `cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test`.
- Never change an applied migration in `src/db.rs`: append a new one.
- Pull requests require agreeing to the [CLA](CLA.md).
