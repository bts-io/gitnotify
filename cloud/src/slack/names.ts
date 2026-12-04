/**
 * Names of the private channels /gitnotify setup creates: `gn-<repo>-activity` and `gn-<repo>-deploys`. Slack
 * channel names are lowercase letters, digits, hyphens and underscores, at most 80 characters.
 */
export type SlackRouteKind = "activity" | "deploys";

/** Slack's limit on a channel name. */
export const MAX_CHANNEL_NAME = 80;
/** Attempts after `name_taken` before a repository's setup gives up. */
export const NAME_ATTEMPTS = 5;

/** The channel name for a repository's `kind` channel; `attempt` 2 and up add `-<attempt>` before the kind. */
export function channelName(fullName: string, kind: SlackRouteKind, attempt = 1): string {
  let slug =
    fullName
      .slice(fullName.indexOf("/") + 1)
      .normalize("NFKD")
      .replace(/\p{M}/gu, "")
      .toLowerCase()
      .replace(/[^a-z0-9_-]+/g, "-")
      .replace(/-+/g, "-")
      .replace(/^[-_]+|[-_]+$/g, "") || "repo";
  const suffix = attempt === 1 ? `-${kind}` : `-${attempt}-${kind}`;
  slug = slug.slice(0, MAX_CHANNEL_NAME - 3 - suffix.length).replace(/[-_]+$/g, "") || "repo";
  return `gn-${slug}${suffix}`;
}
