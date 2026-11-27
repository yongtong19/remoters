export interface AccountUser {
  id: string;
  username: string;
  display_name?: string | null;
  created_at_unix_ms: number;
}

export interface AuthSession {
  token: string;
  user: AccountUser;
  expires_at_unix_ms?: number | null;
}

export interface DeviceRecord {
  device_id: string;
  name: string;
  platform: string;
  host_address?: string | null;
  pairing_code?: string | null;
  sharing: boolean;
  view_only: boolean;
  display_label: string;
  last_seen_unix_ms: number;
  online: boolean;
}

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function apiRequest<T>(
  path: string,
  opts: { method?: string; token?: string; body?: unknown } = {}
): Promise<T> {
  const headers: Record<string, string> = {};
  if (opts.token) {
    headers.Authorization = `Bearer ${opts.token}`;
  }
  let body: string | undefined;
  if (opts.body !== undefined) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(opts.body);
  }
  const res = await fetch(path, {
    method: opts.method || 'GET',
    headers,
    body,
  });
  const text = await res.text();
  let parsed: Record<string, unknown> | null = null;
  try {
    parsed = text ? (JSON.parse(text) as Record<string, unknown>) : null;
  } catch {
    parsed = null;
  }
  if (!res.ok) {
    const msg =
      (parsed && typeof parsed.error === 'string' && parsed.error) ||
      `HTTP ${res.status} ${res.statusText}`;
    throw new ApiError(res.status, msg);
  }
  return parsed as T;
}

export async function detectServerMode(): Promise<boolean> {
  try {
    const res = await fetch('/health', { cache: 'no-store' });
    if (!res.ok) return false;
    const data = (await res.json()) as { status?: string };
    return data?.status === 'ok';
  } catch {
    return false;
  }
}

export async function login(username: string, password: string): Promise<AuthSession> {
  return apiRequest<AuthSession>('/api/v1/auth/login', {
    method: 'POST',
    body: { username, password },
  });
}

export async function register(
  username: string,
  password: string,
  displayName?: string
): Promise<AuthSession> {
  return apiRequest<AuthSession>('/api/v1/auth/register', {
    method: 'POST',
    body: {
      username,
      password,
      display_name: displayName && displayName.trim() ? displayName.trim() : null,
    },
  });
}

export async function fetchMe(token: string): Promise<AccountUser> {
  const data = await apiRequest<{ user: AccountUser }>('/api/v1/auth/me', { token });
  return data.user;
}

export async function logout(token: string): Promise<void> {
  try {
    await fetch('/api/v1/auth/logout', {
      method: 'POST',
      headers: { Authorization: `Bearer ${token}` },
    });
  } catch {
    // ignore network errors on sign out
  }
}

export async function listDevices(token: string): Promise<DeviceRecord[]> {
  const data = await apiRequest<{ devices: DeviceRecord[] }>('/api/v1/devices', { token });
  return data.devices || [];
}

export async function removeDevice(token: string, deviceId: string): Promise<void> {
  await apiRequest<void>(`/api/v1/devices/${encodeURIComponent(deviceId)}`, {
    method: 'DELETE',
    token,
  });
}

export function platformLetter(platform: string): string {
  const lower = (platform || '').toLowerCase();
  if (lower.includes('win')) return 'W';
  if (lower.includes('mac')) return 'M';
  return 'L';
}
