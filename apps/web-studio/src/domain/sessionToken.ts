/** Session token transport shared by the API client and the router auth probe. */
export const SESSION_TOKEN_KEY = "agent-stack-session-token";
export const SESSION_TOKEN_HEADER = "X-Session-Token";

/** Builds the auth header for a stored token; empty when there is no token. */
export function sessionTokenHeaders(
  token: string | null | undefined,
): Record<string, string> {
  return token ? { [SESSION_TOKEN_HEADER]: token } : {};
}
