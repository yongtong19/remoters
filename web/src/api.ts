export interface AccountUser {
  id: string;
  username: string;
  display_name?: string | null;
  created_at_unix_ms: number;
  role?: 'admin' | 'member' | string;
  totp_enabled?: boolean;
}

export interface AuthSession {
  token: string;
  user: AccountUser;
  expires_at_unix_ms?: number | null;
}

export interface HealthInfo {
  serverMode: boolean;
  version?: string;
  registration_mode?: 'open' | 'invite' | 'closed' | string;
  relay_enabled?: boolean;
}

export interface DeviceMetrics {
  cpu_percent?: number | null;
  memory_mb?: number | null;
  encoder?: string | null;
  viewer_count?: number;
  service_mode?: string | null;
  uptime_secs?: number | null;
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
  group_name?: string | null;
  tags?: string[];
  mac_address?: string | null;
  metrics?: DeviceMetrics | null;
  require_approval?: boolean;
  access_role?: 'owner' | 'shared' | string;
  owner_username?: string | null;
  allow_file_transfer?: boolean;
  control_connected?: boolean;
  iroh_endpoint_id?: string | null;
  iroh_relay_url?: string | null;
  iroh_direct_addrs?: string[];
}

export interface UpdateDeviceRequest {
  name?: string;
  group_name?: string;
  tags?: string[];
  mac_address?: string;
  require_approval?: boolean;
}

export interface HostControlSnapshot {
  device_id: string;
  sharing: boolean;
  view_only: boolean;
  privacy_screen: boolean;
  host_address?: string | null;
  pairing_code?: string | null;
  display_label: string;
  active_viewers: number;
  metrics?: DeviceMetrics | null;
}

export type ServerToHostCommand =
  | { type: 'start_share'; view_only?: boolean }
  | { type: 'stop_share' }
  | { type: 'rotate_pairing_code' }
  | { type: 'set_control_mode'; view_only: boolean }
  | { type: 'set_privacy_screen'; enabled: boolean }
  | { type: 'disconnect_peer'; peer_id?: string | null }
  | { type: 'get_snapshot' };

export interface DeviceCommandResponse {
  ok: boolean;
  message?: string | null;
  snapshot?: HostControlSnapshot | null;
}

export interface WolRequest {
  mac_address?: string;
  broadcast_addr?: string;
  relay_via_device_id?: string;
}

export interface WolResponse {
  sent: boolean;
  mac_address: string;
  via: string;
}

export interface HostApprovalResponse {
  approved: boolean;
  reason?: string | null;
}

export interface DeviceShareRecord {
  device_id: string;
  owner_user_id: string;
  grantee_user_id: string;
  grantee_username: string;
  grantee_display_name?: string | null;
  permission: 'view_only' | 'control' | string;
  allow_file_transfer: boolean;
  require_approval: boolean;
  expires_at_unix_ms?: number | null;
  created_at_unix_ms: number;
}

export interface CreateDeviceShareRequest {
  username: string;
  permission: 'view_only' | 'control';
  allow_file_transfer: boolean;
  require_approval: boolean;
  expires_in_secs?: number | null;
}

export interface GuestInviteRecord {
  id: string;
  code: string;
  device_id: string;
  label?: string | null;
  permission: 'view_only' | 'control' | string;
  max_uses: number;
  uses_count: number;
  expires_at_unix_ms: number;
  revoked_at_unix_ms?: number | null;
  created_at_unix_ms: number;
}

export interface CreateGuestInviteRequest {
  label?: string | null;
  permission: 'view_only' | 'control';
  max_uses: number;
  expires_in_secs: number;
}

export interface GuestInvitePublicInfo {
  code: string;
  device_name: string;
  platform: string;
  online: boolean;
  sharing: boolean;
  permission: 'view_only' | 'control' | string;
  label?: string | null;
  require_approval: boolean;
  expires_at_unix_ms: number;
  uses_remaining?: number | null;
}

export interface GuestRedeemResponse {
  guest_token: string;
  device_id: string;
  device_name: string;
  host_address?: string | null;
  pairing_code?: string | null;
  permission: 'view_only' | 'control' | string;
  view_only: boolean;
  require_approval: boolean;
  expires_at_unix_ms: number;
}

export interface AuditLogRecord {
  id: string;
  user_id?: string | null;
  actor_username?: string | null;
  device_id?: string | null;
  event_type: string;
  source_ip?: string | null;
  protocol?: string | null;
  duration_ms?: number | null;
  details?: Record<string, unknown> | null;
  created_at_unix_ms: number;
}

export interface UserSessionRecord {
  session_id: string;
  device_label?: string | null;
  ip_address?: string | null;
  created_at_unix_ms: number;
  last_used_unix_ms: number;
  expires_at_unix_ms: number;
  current: boolean;
}

export interface TotpSetupResponse {
  secret: string;
  otpauth_uri: string;
  qr_code_data_url?: string | null;
}

export interface RegistrationInviteRecord {
  id: string;
  code: string;
  created_by_user_id: string;
  max_uses: number;
  uses_count: number;
  expires_at_unix_ms?: number | null;
  revoked_at_unix_ms?: number | null;
  created_at_unix_ms: number;
}

export interface CreateRegistrationInviteRequest {
  max_uses?: number;
  expires_in_secs?: number | null;
}

export interface RelayInfoResponse {
  enabled: boolean;
  mode?: 'iroh' | 'disabled' | string;
  relay_addr?: string | null;
  iroh_relay_url?: string | null;
}

export interface IceServerConfig {
  urls: string | string[];
  username?: string;
  credential?: string;
}

export interface WebRtcIceServersResponse {
  ice_servers: IceServerConfig[];
}

export class ApiError extends Error {
  status: number;
  totpRequired: boolean;
  constructor(status: number, message: string, totpRequired = false) {
    super(message);
    this.status = status;
    this.totpRequired = totpRequired;
  }
}

export function detectBrowserDeviceLabel(): string {
  if (typeof navigator === 'undefined') return 'Web Console';
  const ua = navigator.userAgent || '';
  let os = 'Browser';
  if (/iPhone|iPad|iPod/i.test(ua)) os = 'iOS';
  else if (/Android/i.test(ua)) os = 'Android';
  else if (/Mac OS X|Macintosh/i.test(ua)) os = 'macOS';
  else if (/Windows/i.test(ua)) os = 'Windows';
  else if (/Linux/i.test(ua)) os = 'Linux';
  return `Web Console (${os})`;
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
    const totpRequired = Boolean(parsed && parsed.totp_required === true);
    throw new ApiError(res.status, msg, totpRequired);
  }
  return parsed as T;
}

export async function fetchHealthInfo(): Promise<HealthInfo> {
  try {
    const res = await fetch('/health', { cache: 'no-store' });
    if (!res.ok) return { serverMode: false };
    const data = (await res.json()) as {
      status?: string;
      version?: string;
      registration_mode?: string;
      relay_enabled?: boolean;
    };
    if (data?.status !== 'ok') return { serverMode: false };
    return {
      serverMode: true,
      version: data.version,
      registration_mode: data.registration_mode || 'open',
      relay_enabled: Boolean(data.relay_enabled),
    };
  } catch {
    return { serverMode: false };
  }
}

export async function fetchRelayInfo(): Promise<RelayInfoResponse> {
  try {
    return await apiRequest<RelayInfoResponse>('/api/v1/relay/info');
  } catch {
    return { enabled: false, mode: 'disabled', relay_addr: null, iroh_relay_url: null };
  }
}

export async function fetchIceServers(opts: {
  authToken?: string;
  guestToken?: string;
}): Promise<RTCIceServer[]> {
  try {
    const headers: Record<string, string> = {};
    let path = '/api/v1/webrtc/ice-servers';
    if (opts.authToken) {
      headers.Authorization = `Bearer ${opts.authToken}`;
    } else if (opts.guestToken) {
      headers['X-Guest-Token'] = opts.guestToken;
      path = `/api/v1/webrtc/ice-servers?guest_token=${encodeURIComponent(opts.guestToken)}`;
    }
    const res = await fetch(path, {
      method: 'GET',
      headers,
      cache: 'no-store',
    });
    if (!res.ok) return [];
    const data = (await res.json()) as Partial<WebRtcIceServersResponse>;
    if (!Array.isArray(data?.ice_servers)) return [];
    const out: RTCIceServer[] = [];
    for (const entry of data.ice_servers) {
      if (!entry || !entry.urls) continue;
      const item: RTCIceServer = { urls: entry.urls };
      if (entry.username) item.username = entry.username;
      if (entry.credential) item.credential = entry.credential;
      out.push(item);
    }
    return out;
  } catch {
    return [];
  }
}

export async function login(
  username: string,
  password: string,
  totpCode?: string
): Promise<AuthSession> {
  const body: Record<string, unknown> = {
    username,
    password,
    device_label: detectBrowserDeviceLabel(),
  };
  if (totpCode && totpCode.trim()) {
    body.totp_code = totpCode.trim();
  }
  return apiRequest<AuthSession>('/api/v1/auth/login', {
    method: 'POST',
    body,
  });
}

export async function register(
  username: string,
  password: string,
  displayName?: string,
  inviteCode?: string
): Promise<AuthSession> {
  const body: Record<string, unknown> = {
    username,
    password,
    display_name: displayName && displayName.trim() ? displayName.trim() : null,
    device_label: detectBrowserDeviceLabel(),
  };
  if (inviteCode && inviteCode.trim()) {
    body.invite_code = inviteCode.trim();
  }
  return apiRequest<AuthSession>('/api/v1/auth/register', {
    method: 'POST',
    body,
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

export async function changePassword(
  token: string,
  currentPassword: string,
  newPassword: string
): Promise<void> {
  await apiRequest<void>('/api/v1/auth/password', {
    method: 'POST',
    token,
    body: {
      current_password: currentPassword,
      new_password: newPassword,
    },
  });
}

export async function listSessions(token: string): Promise<UserSessionRecord[]> {
  const data = await apiRequest<{ sessions: UserSessionRecord[] }>('/api/v1/auth/sessions', {
    token,
  });
  return data.sessions || [];
}

export async function revokeSession(token: string, sessionId: string): Promise<void> {
  await apiRequest<void>(`/api/v1/auth/sessions/${encodeURIComponent(sessionId)}`, {
    method: 'DELETE',
    token,
  });
}

export async function setupTotp(token: string): Promise<TotpSetupResponse> {
  return apiRequest<TotpSetupResponse>('/api/v1/auth/2fa/setup', {
    method: 'POST',
    token,
  });
}

export async function enableTotp(token: string, code: string): Promise<void> {
  await apiRequest<void>('/api/v1/auth/2fa/enable', {
    method: 'POST',
    token,
    body: { code: code.trim() },
  });
}

export async function disableTotp(
  token: string,
  opts: { password?: string; code?: string }
): Promise<void> {
  const body: Record<string, string> = {};
  if (opts.password && opts.password.trim()) body.password = opts.password;
  if (opts.code && opts.code.trim()) body.code = opts.code.trim();
  await apiRequest<void>('/api/v1/auth/2fa/disable', {
    method: 'POST',
    token,
    body,
  });
}

export async function listRegistrationInvites(
  token: string
): Promise<RegistrationInviteRecord[]> {
  const data = await apiRequest<{ invites: RegistrationInviteRecord[] }>('/api/v1/admin/invites', {
    token,
  });
  return data.invites || [];
}

export async function createRegistrationInvite(
  token: string,
  req: CreateRegistrationInviteRequest
): Promise<RegistrationInviteRecord> {
  const data = await apiRequest<{ invite: RegistrationInviteRecord }>('/api/v1/admin/invites', {
    method: 'POST',
    token,
    body: req,
  });
  return data.invite;
}

export async function revokeRegistrationInvite(token: string, inviteId: string): Promise<void> {
  await apiRequest<void>(`/api/v1/admin/invites/${encodeURIComponent(inviteId)}`, {
    method: 'DELETE',
    token,
  });
}

export async function listDevices(token: string): Promise<DeviceRecord[]> {
  const data = await apiRequest<{ devices: DeviceRecord[] }>('/api/v1/devices', { token });
  return data.devices || [];
}

export async function updateDevice(
  token: string,
  deviceId: string,
  patch: UpdateDeviceRequest
): Promise<DeviceRecord> {
  const data = await apiRequest<{ device: DeviceRecord }>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}`,
    {
      method: 'PATCH',
      token,
      body: patch,
    }
  );
  return data.device;
}

export async function removeDevice(token: string, deviceId: string): Promise<void> {
  await apiRequest<void>(`/api/v1/devices/${encodeURIComponent(deviceId)}`, {
    method: 'DELETE',
    token,
  });
}

export async function sendDeviceCommand(
  token: string,
  deviceId: string,
  command: ServerToHostCommand
): Promise<DeviceCommandResponse> {
  return apiRequest<DeviceCommandResponse>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/commands`,
    {
      method: 'POST',
      token,
      body: command,
    }
  );
}

export async function sendDeviceWol(
  token: string,
  deviceId: string,
  req: WolRequest = {}
): Promise<WolResponse> {
  return apiRequest<WolResponse>(`/api/v1/devices/${encodeURIComponent(deviceId)}/wol`, {
    method: 'POST',
    token,
    body: req,
  });
}

export async function requestHostApproval(
  deviceId: string,
  opts: { token?: string; guestToken?: string; viewerLabel?: string }
): Promise<HostApprovalResponse> {
  const body: Record<string, unknown> = {};
  if (opts.viewerLabel) body.viewer_label = opts.viewerLabel;
  if (opts.guestToken) body.guest_token = opts.guestToken;
  return apiRequest<HostApprovalResponse>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/approval`,
    {
      method: 'POST',
      token: opts.token,
      body,
    }
  );
}

export async function listDeviceShares(
  token: string,
  deviceId: string
): Promise<DeviceShareRecord[]> {
  const data = await apiRequest<{ shares: DeviceShareRecord[] }>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/shares`,
    { token }
  );
  return data.shares || [];
}

export async function createDeviceShare(
  token: string,
  deviceId: string,
  req: CreateDeviceShareRequest
): Promise<DeviceShareRecord> {
  const data = await apiRequest<{ share: DeviceShareRecord }>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/shares`,
    {
      method: 'POST',
      token,
      body: req,
    }
  );
  return data.share;
}

export async function revokeDeviceShare(
  token: string,
  deviceId: string,
  granteeUserId: string
): Promise<void> {
  await apiRequest<void>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/shares/${encodeURIComponent(granteeUserId)}`,
    {
      method: 'DELETE',
      token,
    }
  );
}

export async function listGuestInvites(
  token: string,
  deviceId: string
): Promise<GuestInviteRecord[]> {
  const data = await apiRequest<{ invites: GuestInviteRecord[] }>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/guest-invites`,
    { token }
  );
  return data.invites || [];
}

export async function createGuestInvite(
  token: string,
  deviceId: string,
  req: CreateGuestInviteRequest
): Promise<GuestInviteRecord> {
  const data = await apiRequest<{ invite: GuestInviteRecord }>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/guest-invites`,
    {
      method: 'POST',
      token,
      body: req,
    }
  );
  return data.invite;
}

export async function revokeGuestInvite(
  token: string,
  deviceId: string,
  inviteId: string
): Promise<void> {
  await apiRequest<void>(
    `/api/v1/devices/${encodeURIComponent(deviceId)}/guest-invites/${encodeURIComponent(inviteId)}`,
    {
      method: 'DELETE',
      token,
    }
  );
}

export async function getGuestInvitePublic(code: string): Promise<GuestInvitePublicInfo> {
  return apiRequest<GuestInvitePublicInfo>(`/api/v1/guest/${encodeURIComponent(code)}`);
}

export async function redeemGuestInvite(code: string): Promise<GuestRedeemResponse> {
  return apiRequest<GuestRedeemResponse>(`/api/v1/guest/${encodeURIComponent(code)}/redeem`, {
    method: 'POST',
    body: {},
  });
}

export async function listAuditLogs(
  token: string,
  opts: { deviceId?: string; limit?: number } = {}
): Promise<AuditLogRecord[]> {
  const params = new URLSearchParams();
  if (opts.deviceId) params.set('device_id', opts.deviceId);
  if (opts.limit) params.set('limit', String(opts.limit));
  const qs = params.toString();
  const path = qs ? `/api/v1/audit?${qs}` : '/api/v1/audit';
  const data = await apiRequest<{ logs: AuditLogRecord[] }>(path, { token });
  return data.logs || [];
}

export function isOwnedDevice(device: DeviceRecord): boolean {
  return !device.access_role || device.access_role === 'owner';
}

export function platformLetter(platform: string): string {
  const lower = (platform || '').toLowerCase();
  if (lower.includes('win')) return 'W';
  if (lower.includes('mac')) return 'M';
  return 'L';
}

export function formatPlatformName(platform: string): string {
  const raw = (platform || '').trim();
  if (!raw) return 'Desktop';
  const lower = raw.toLowerCase();
  if (lower === 'macos' || lower === 'darwin') return 'macOS';
  if (lower === 'windows' || lower === 'win32') return 'Windows';
  if (lower === 'linux') return 'Linux';
  return raw;
}
