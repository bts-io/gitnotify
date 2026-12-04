import { vi } from "vitest";
import { json } from "./helpers";

export type SlackCall = { method: string; token: string | null; args: Record<string, string> };

/**
 * A fake Slack workspace plus GitHub, behind one fetch spy. Slack: Web API methods (form posts with the bot token)
 * and response_url posts. GitHub: the user administers repo 1 (installation 11) and only reads repo 2.
 */
export function fakeSlack(
  opts: {
    /** users.info answers for these users: admin, owner, or a plain member. Others get user_not_found. */
    roles?: Record<string, "admin" | "owner" | "primary_owner" | "member">;
    /** users.info fails with this error for everyone. */
    usersInfoError?: string;
    /** Channel names that already exist in the workspace (conversations.create answers name_taken). */
    taken?: string[];
    /** conversations.create refuses with this error. */
    createError?: string;
    /** Scopes granted to the bot, checked when looking up public channels. */
    scopes?: string[];
    /** The Nth conversations.create (1-based) answers 429 with this Retry-After, once. */
    limitCreate?: { nth: number; after: string };
  } = {},
) {
  const calls: SlackCall[] = [];
  const responses: { url: string; body: { response_type?: string; text?: string } }[] = [];
  const github: string[] = [];
  const taken = new Set(opts.taken ?? []);
  /** Channels by id: name, privacy, members, and whether they still exist. */
  const channels = new Map<
    string,
    { name: string; private: boolean; members: Set<string>; gone?: boolean }
  >();
  let next = 100;
  let creates = 0;
  let limited = false;

  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const method = init?.method ?? "GET";
    if (url.startsWith("https://slack.com/api/")) {
      const name = url.slice("https://slack.com/api/".length);
      const args = Object.fromEntries(new URLSearchParams(String(init?.body ?? "")));
      const token = new Headers(init?.headers).get("authorization");
      calls.push({ method: name, token, args });
      if (name === "users.info") {
        if (opts.usersInfoError) return json(200, { ok: false, error: opts.usersInfoError });
        const role = opts.roles?.[args.user ?? ""];
        if (!role) return json(200, { ok: false, error: "user_not_found" });
        return json(200, {
          ok: true,
          user: {
            id: args.user,
            is_admin: role === "admin" || role === "owner" || role === "primary_owner",
            is_owner: role === "owner" || role === "primary_owner",
            is_primary_owner: role === "primary_owner",
          },
        });
      }
      if (name === "conversations.create") {
        creates++;
        if (opts.limitCreate && creates === opts.limitCreate.nth && !limited) {
          limited = true;
          return new Response(JSON.stringify({ ok: false, error: "ratelimited" }), {
            status: 429,
            headers: { "retry-after": opts.limitCreate.after },
          });
        }
        if (opts.createError) return json(200, { ok: false, error: opts.createError });
        if (taken.has(args.name ?? "")) return json(200, { ok: false, error: "name_taken" });
        const id = `C${next++}`;
        taken.add(args.name!);
        channels.set(id, { name: args.name!, private: args.is_private === "true", members: new Set() });
        return json(200, {
          ok: true,
          channel: { id, name: args.name, is_private: args.is_private === "true", is_archived: false },
        });
      }
      if (name === "conversations.info") {
        const ch = channels.get(args.channel ?? "");
        if (!ch || ch.gone) return json(200, { ok: false, error: "channel_not_found" });
        if (!ch.private && !opts.scopes?.includes("channels:read"))
          return json(200, { ok: false, error: "missing_scope" });
        return json(200, {
          ok: true,
          channel: { id: args.channel, name: ch.name, is_private: ch.private, is_archived: false },
        });
      }
      if (name === "conversations.invite") {
        const ch = channels.get(args.channel ?? "");
        if (!ch || ch.gone) return json(200, { ok: false, error: "channel_not_found" });
        if (ch.members.has(args.users ?? "")) return json(200, { ok: false, error: "already_in_channel" });
        ch.members.add(args.users ?? "");
        return json(200, {
          ok: true,
          channel: { id: args.channel, name: ch.name, is_private: ch.private, is_archived: false },
        });
      }
      if (name === "conversations.setPurpose") {
        const ch = channels.get(args.channel ?? "");
        return ch && !ch.gone
          ? json(200, { ok: true, purpose: args.purpose })
          : json(200, { ok: false, error: "channel_not_found" });
      }
      return json(200, { ok: false, error: "unknown_method" });
    }
    if (url.startsWith("https://hooks.slack.com/")) {
      responses.push({ url, body: JSON.parse(String(init?.body ?? "{}")) });
      return new Response("ok");
    }
    github.push(`${method} ${url}`);
    if (url === "https://github.com/login/oauth/access_token") return json(200, { access_token: "gho_test" });
    if (url.endsWith("/user")) return json(200, { id: 78293294, login: "h1n054ur" });
    if (url.includes("/user/installations?")) return json(200, { installations: [{ id: 11 }] });
    if (url.includes("/user/installations/11/repositories"))
      return json(200, {
        repositories: [
          { id: 1, full_name: "h1n054ur/admin-repo", private: false, permissions: { admin: true } },
          { id: 2, full_name: "someone/read-only", private: true, permissions: { admin: false, pull: true } },
        ],
      });
    if (url.includes("/applications/")) return new Response(null, { status: 204 });
    return json(404, {});
  });

  return {
    calls,
    responses,
    github,
    channels,
    /** Seeds a channel as if setup had made it earlier (private, the admin a member). */
    existing(id: string, name: string, members: string[] = [], isPrivate = true) {
      taken.add(name);
      channels.set(id, { name, private: isPrivate, members: new Set(members) });
    },
    /** Deletes a channel (or removes the bot from a private one: Slack answers the same). */
    remove(id: string) {
      const ch = channels.get(id);
      if (ch) ch.gone = true;
    },
    /** Someone turned a private channel public. */
    publicize(id: string) {
      const ch = channels.get(id);
      if (ch) ch.private = false;
    },
    methods: () => calls.map((c) => c.method),
  };
}
