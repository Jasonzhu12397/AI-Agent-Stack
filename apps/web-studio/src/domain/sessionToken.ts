/** Session token transport shared by the API client and the router auth probe. */
export const SESSION_TOKEN_KEY = "agent-stack-session-token";
export const SESSION_TOKEN_HEADER = "X-Session-Token";

// The browser session is carried by the server's HttpOnly cookie. This
// in-memory copy exists only for transports that cannot send the cookie
// (private webviews and some SSE/WebSocket paths); it is never persisted, so an
// XSS payload cannot read a long-lived token out of localStorage and a reload
// starts without one.
let inMemoryToken = "";

try {
  // Remove a token persisted by an older console build.
  window.localStorage.removeItem(SESSION_TOKEN_KEY);
} catch {
  // Storage can be unavailable in a private webview.
}

export function getSessionToken(): string {
  return inMemoryToken;
}

export function setSessionToken(token: string): void {
  inMemoryToken = token;
}

/** Builds the auth header for a stored token; empty when there is no token. */
export function sessionTokenHeaders(
  token: string | null | undefined,
): Record<string, string> {
  return token ? { [SESSION_TOKEN_HEADER]: token } : {};
}
