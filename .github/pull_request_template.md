## What changed and why?

<!-- Describe the change and the reason for it. -->

## Linked issue

<!-- Link the issue if there is one. -->

## Checks

Tick the checks that apply. See [CONTRIBUTING.md](https://github.com/bts-io/gitnotify/blob/main/CONTRIBUTING.md).

- [ ] Ran the cloud checks with `cd cloud && bun install && bunx biome ci . && bun run check && bun run test`.
- [ ] Ran the self-hosted checks with `cd selfhosted && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked`.
- [ ] Updated the golden cases for card changes or changes to what the Worker decides with `bun run golden:export` from `cloud/`.
- [ ] Updated the docs if this change affects how people use GitNotify.

Pull requests are reviewed here, applied upstream with the author credited, and closed with a link to the snapshot that contains the change.
