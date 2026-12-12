/**
 * Pure navigation guard decisions. The router only reads this module's
 * `resolveNavigation`; authorization is enforced here, never by hiding menu items.
 */

export interface GuardRoute {
  path: string;
  fullPath: string;
  name?: unknown;
  meta: Record<string, unknown>;
}

export type GuardDecision =
  | { kind: "allow" }
  | { kind: "redirect-login"; next: string }
  | { kind: "redirect-home" }
  | { kind: "forbidden" };

export interface GuardContext {
  authenticated: boolean;
  loading: boolean;
  /** Set when the auth probe returned 403: the member is logged in but lacks the role. */
  forbidden?: boolean;
}

/**
 * A post-login destination must stay on this site. Protocol-relative,
 * absolute, backslash and control-character values are rejected rather than
 * being handed to `window.location.assign`.
 */
export function safeNextPath(value: unknown, fallback = "/"): string {
  if (typeof value !== "string" || value.length === 0 || value.length > 2048) return fallback;
  if (!value.startsWith("/") || value.startsWith("//") || value.includes("\\")) return fallback;
  for (const char of value) {
    const code = char.charCodeAt(0);
    if (code < 0x21 || code > 0x7e) return fallback;
  }
  return value;
}

export function resolveNavigation(to: GuardRoute, ctx: GuardContext): GuardDecision {
  if (ctx.loading) return { kind: "allow" };
  if (ctx.forbidden) return { kind: "forbidden" };

  const requiresAuth = to.meta.requiresAuth === true;
  if (requiresAuth && !ctx.authenticated) {
    const next = encodeURIComponent(to.fullPath);
    return { kind: "redirect-login", next: `/login?next=${next}` };
  }
  if (to.path === "/login" && ctx.authenticated) {
    return { kind: "redirect-home" };
  }
  return { kind: "allow" };
}
