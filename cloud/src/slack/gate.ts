import { slackApi } from "./api";
import { workspaceByTeam, workspaceToken } from "./store";

export async function mayManage(
  env: Env,
  team: string,
  userId: string,
): Promise<"ok" | "not-installed" | "not-allowed" | "unknown"> {
  const workspace = await workspaceByTeam(env.DB, team);
  if (workspace?.status !== "active") return "not-installed";
  if (userId === workspace.installedBy) return "ok";
  try {
    const token = await workspaceToken(env.DB, team, env.GITNOTIFY_MASTER_KEY);
    if (!token) return "unknown";
    const result = await slackApi(token, "users.info", { user: userId }, { maxWait: 0 });
    if (!result.ok) return result.error === "user_not_found" ? "not-allowed" : "unknown";
    const user = result.user as
      | { is_admin?: boolean; is_owner?: boolean; is_primary_owner?: boolean }
      | undefined;
    return user?.is_admin || user?.is_owner || user?.is_primary_owner ? "ok" : "not-allowed";
  } catch {
    return "unknown";
  }
}
