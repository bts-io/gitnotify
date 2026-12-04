import {
  type RelayPayload,
  loadRelay as sharedLoadRelay,
  newRelaySecret as sharedNewRelaySecret,
  sendEmailDigest as sharedSendEmailDigest,
} from "../shared/email";

export {
  builtInAddress,
  builtInEmail,
  explainRelay,
  postRelay,
  RELAY_REPO,
  type Relay,
  type RelayPayload,
  relayUrlProblem,
  sendBuiltIn,
} from "../shared/email";

const space = (id: string) => ({ table: "discord_email_relays", column: "guild_id", id }) as const;
export const loadRelay = (env: Env, guildId: string) => sharedLoadRelay(env, space(guildId));
export const newRelaySecret = (env: Env, guildId: string, now = Date.now()) =>
  sharedNewRelaySecret(env, space(guildId), now);
export const sendEmailDigest = (env: Env, guildId: string, id: string, payload: RelayPayload) =>
  sharedSendEmailDigest(env, space(guildId), id, payload);
