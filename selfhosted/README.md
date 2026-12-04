# GitNotify, self-hosted

GitNotify as one binary or container on your own server, with SQLite and no required Cloudflare account. It serves Discord, Slack and Telegram from the same process.

Docker Compose pulls `ghcr.io/bts-io/gitnotify:latest`. GitHub Releases also has standalone Linux binaries and checksums for AMD64 and ARM64. The install guide covers both options and building from source. [Install](../docs/self-hosting-install.md) · [GitHub Releases](https://github.com/bts-io/gitnotify/releases)

Self-hosting guides:

- [Overview](../docs/self-hosting.md)
- [Configuration](../docs/self-hosting-configuration.md)
- [Public URL](../docs/self-hosting-public-url.md)
- [GitHub App](../docs/self-hosting-github-app.md)
- [Discord](../docs/self-hosting-discord.md)
- [Slack](../docs/self-hosting-slack.md)
- [Telegram](../docs/self-hosting-telegram.md)
- [Email](../docs/self-hosting-email.md)
- [Operations](../docs/self-hosting-operations.md)

Development checks:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```
