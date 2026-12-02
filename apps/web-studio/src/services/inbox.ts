import { request } from "./http";

export type InboxItem = {
  id: string;
  tenant_id: string | null;
  project_id: string | null;
  kind: string;
  title: string;
  body: string;
  link: string;
  created_at: string;
  is_read: boolean;
};

export type InboxSnapshot = {
  results: InboxItem[];
  unread: number;
};

export function fetchInbox(): Promise<InboxSnapshot> {
  return request<InboxSnapshot>("/api/v1/notifications/inbox/");
}

export function markInboxItemRead(id: string): Promise<{ id: string; is_read: boolean }> {
  return request(`/api/v1/notifications/inbox/${id}/read/`, { method: "POST", body: "{}" });
}

export function markInboxRead(): Promise<{ marked: number }> {
  return request("/api/v1/notifications/inbox/", { method: "POST", body: "{}" });
}
