/**
 * What GitNotify sends (protocol version 1). The digest mirrors GitNotify core's `Digest`: raw GitHub text, which
 * the templates escape. A `test` carries no digest: it only proves the relay, the secret and the address work.
 */

export type DigestIncident = {
  repo: string;
  kind: "ci" | "deploy";
  scope: string;
  label?: string;
  owner?: string;
  pr?: number;
  prUrl?: string;
  failures: number;
  openedAt: number;
  resolvedAt?: number;
  resolvedNumber?: number;
};

export type DigestPr = {
  repo: string;
  number: number;
  title: string;
  url: string;
  author: string;
  people: string[];
  since: number;
};

export type Digest = {
  at: number;
  since: number;
  reader?: string;
  open: DigestIncident[];
  resolved: DigestIncident[];
  reviews: DigestPr[];
  changes: DigestPr[];
};

export type Payload = {
  version: 1;
  platform?: "discord" | "slack" | "telegram";
  kind: "digest" | "test";
  /** The GitHub login whose digest this is: the relay looks up the address itself. */
  reader: string;
  /** IANA time zone and the scheduled instant (ms), for "Morning digest · Thursday 09:00". */
  tz: string;
  slot: number;
  /** The Discord server's name, for the footer. */
  server?: string;
  digest?: Digest;
};
