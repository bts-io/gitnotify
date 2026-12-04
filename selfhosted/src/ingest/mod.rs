//! The path from a signed GitHub webhook to marked spaces: the ingress (`github`, cloud/src/index.ts:51), the queue
//! consumer's entity and intent handling (`entity`, cloud/src/queue.ts:40 to 158) and the repository fan-out
//! (`fanout`, the `fanOut` functions of the three integrations). Like queue.ts it sits above core and the
//! integrations, so it may use both.
pub mod entity;
pub mod fanout;
pub mod github;
