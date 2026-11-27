import React, { useEffect, useState } from 'react';
import { AccountUser, DeviceRecord } from '../api';
import { StringKey } from '../i18n';
import {
  CodecChoice,
  ResolutionPreset,
  computeNativeLandscapeSize,
} from '../webrtc/protocol';

export type HomeSection = 'devices' | 'connect' | 'account' | 'device-detail';

export function platformCode(platform: string): 'WIN' | 'MAC' | 'LNX' {
  const lower = (platform || '').toLowerCase();
  if (lower.includes('win')) return 'WIN';
  if (lower.includes('mac') || lower.includes('darwin')) return 'MAC';
  return 'LNX';
}

function formatPlatformName(platform: string): string {
  const raw = (platform || '').trim();
  if (!raw) return 'Desktop';
  const lower = raw.toLowerCase();
  if (lower === 'macos' || lower === 'darwin') return 'macOS';
  if (lower === 'windows' || lower === 'win32') return 'Windows';
  if (lower === 'linux') return 'Linux';
  return raw;
}

export interface ConnectFormState {
  address: string;
  code: string;
  resolutionPreset: ResolutionPreset;
  codec: CodecChoice;
  maxFps: number | null;
  bitrateMbps: number | null;
  notice: string;
  noticeIsError: boolean;
}

export interface AuthFormState {
  mode: 'signin' | 'register';
  username: string;
  displayName: string;
  password: string;
  showPassword: boolean;
  busy: boolean;
  error: string;
}

interface HomeWorkspaceProps {
  t: (key: StringKey) => string;
  serverMode: boolean;
  section: HomeSection;
  selectedDeviceId: string | null;
  user: AccountUser | null;
  devices: DeviceRecord[];
  devicesError: string;
  connectForm: ConnectFormState;
  authForm: AuthFormState;
  onSelectSection: (section: HomeSection, deviceId?: string | null) => void;
  onRefreshDevices: () => void;
  onConnectDevice: (device: DeviceRecord) => void;
  onDeleteDevice: (deviceId: string) => void;
  onUpdateConnectForm: (patch: Partial<ConnectFormState>) => void;
  onSubmitConnect: () => void;
  onUpdateAuthForm: (patch: Partial<AuthFormState>) => void;
  onSubmitAuth: () => void;
  onSignOut: () => void;
}

export function formatResolutionLabel(
  preset: ResolutionPreset,
  t: (key: StringKey) => string
): string {
  const native = computeNativeLandscapeSize();
  switch (preset) {
    case 'native':
      return `${t('resolutionNative')} ${native.width}×${native.height}`;
    case 'auto':
      return t('resolutionAuto');
    case '1080p':
      return '1920 × 1080';
    case '1440p':
      return '2560 × 1440';
    case '4k':
      return '3840 × 2160';
  }
}

const RefreshIcon: React.FC = () => (
  <svg
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.9"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8" />
    <path d="M21 3v5h-5" />
    <path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16" />
    <path d="M8 16H3v5" />
  </svg>
);

export const HomeWorkspace: React.FC<HomeWorkspaceProps> = ({
  t,
  serverMode,
  section,
  selectedDeviceId,
  user,
  devices,
  devicesError,
  connectForm,
  authForm,
  onSelectSection,
  onRefreshDevices,
  onConnectDevice,
  onDeleteDevice,
  onUpdateConnectForm,
  onSubmitConnect,
  onUpdateAuthForm,
  onSubmitAuth,
  onSignOut,
}) => {
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [copiedAddr, setCopiedAddr] = useState(false);
  const signedIn = serverMode && !!user;
  const selectedDevice =
    section === 'device-detail'
      ? devices.find((d) => d.device_id === selectedDeviceId) || null
      : null;

  useEffect(() => {
    setCopiedAddr(false);
  }, [selectedDeviceId]);

  const handleCopyAddress = (addr: string) => {
    navigator.clipboard
      ?.writeText(addr)
      .then(() => {
        setCopiedAddr(true);
        window.setTimeout(() => setCopiedAddr(false), 1500);
      })
      .catch(() => {});
  };

  const resOptions: ResolutionPreset[] = ['native', 'auto', '1080p', '1440p', '4k'];
  const codecOptions: { value: CodecChoice; label: string }[] = [
    { value: 'auto', label: t('optAuto') },
    { value: 'h264', label: 'H.264' },
    { value: 'hevc', label: 'HEVC' },
  ];
  const fpsOptions: { value: number | null; label: string }[] = [
    { value: null, label: t('optAuto') },
    { value: 60, label: '60' },
    { value: 90, label: '90' },
    { value: 120, label: '120 Hz' },
  ];
  const bitrateOptions: { value: number | null; label: string }[] = [
    { value: null, label: t('optAuto') },
    { value: 25, label: '25' },
    { value: 50, label: '50' },
    { value: 80, label: '80' },
    { value: 100, label: '100M' },
  ];

  const renderAdvancedOptions = (idPrefix: string) => (
    <div className={`advanced-disclosure ${advancedOpen ? 'open' : ''}`}>
      <button
        type="button"
        className="advanced-disclosure-btn"
        aria-expanded={advancedOpen}
        onClick={() => setAdvancedOpen((v) => !v)}
      >
        <span>
          {t('advancedOptions')} <span className="advanced-chevron-inline">▾</span>
        </span>
      </button>

      {advancedOpen && (
        <div className="advanced-disclosure-body">
          <div className="field">
            <label className="field-label" htmlFor={`${idPrefix}-resolution`}>
              {t('displayResolution')}
            </label>
            <select
              id={`${idPrefix}-resolution`}
              className="select-input"
              value={connectForm.resolutionPreset}
              onChange={(e) =>
                onUpdateConnectForm({ resolutionPreset: e.target.value as ResolutionPreset })
              }
            >
              {resOptions.map((opt) => (
                <option key={opt} value={opt}>
                  {formatResolutionLabel(opt, t)}
                </option>
              ))}
            </select>
            <div className="field-hint">{t('displayResolutionHint')}</div>
          </div>

          <div className="quality-list">
            <div className="quality-row">
              <span className="quality-row-label">{t('codec')}</span>
              <div className="segmented">
                {codecOptions.map((o) => (
                  <button
                    key={o.value}
                    type="button"
                    className={`seg-btn ${connectForm.codec === o.value ? 'active' : ''}`}
                    onClick={() => onUpdateConnectForm({ codec: o.value })}
                  >
                    {o.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="quality-row">
              <span className="quality-row-label">{t('frameRate')}</span>
              <div className="segmented">
                {fpsOptions.map((o) => (
                  <button
                    key={String(o.value)}
                    type="button"
                    className={`seg-btn ${connectForm.maxFps === o.value ? 'active' : ''}`}
                    onClick={() => onUpdateConnectForm({ maxFps: o.value })}
                  >
                    {o.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="quality-row">
              <span className="quality-row-label">{t('bitrate')}</span>
              <div className="segmented">
                {bitrateOptions.map((o) => (
                  <button
                    key={String(o.value)}
                    type="button"
                    className={`seg-btn ${connectForm.bitrateMbps === o.value ? 'active' : ''}`}
                    onClick={() => onUpdateConnectForm({ bitrateMbps: o.value })}
                  >
                    {o.label}
                  </button>
                ))}
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );

  const handlePasteCode = async () => {
    try {
      const text = await navigator.clipboard.readText();
      onUpdateConnectForm({ code: (text || '').trim(), notice: '', noticeIsError: false });
    } catch {
      onUpdateConnectForm({ notice: t('errClipboardDenied'), noticeIsError: true });
    }
  };

  const renderAuthView = () => {
    const isReg = authForm.mode === 'register';
    return (
      <div className="calm-stage">
        <div className="calm-block">
          <div className="calm-head">
            <h1 className="calm-title">
              {isReg ? t('titleCreateAccount') : t('titleSignIn')}
            </h1>
            <p className="calm-subtitle">{t('authSubtitle')}</p>
          </div>

          <div className="segmented" style={{ alignSelf: 'flex-start' }}>
            <button
              type="button"
              className={`seg-btn ${!isReg ? 'active' : ''}`}
              disabled={authForm.busy}
              onClick={() => onUpdateAuthForm({ mode: 'signin', error: '' })}
            >
              {t('signIn')}
            </button>
            <button
              type="button"
              className={`seg-btn ${isReg ? 'active' : ''}`}
              disabled={authForm.busy}
              onClick={() => onUpdateAuthForm({ mode: 'register', error: '' })}
            >
              {t('createAccount')}
            </button>
          </div>

          <form
            className="flat-form"
            onSubmit={(e) => {
              e.preventDefault();
              onSubmitAuth();
            }}
          >
            <div className="field">
              <label className="field-label" htmlFor="auth-username">
                {t('username')}
              </label>
              <input
                id="auth-username"
                className="text-input"
                type="text"
                autoComplete="username"
                autoCapitalize="none"
                autoCorrect="off"
                placeholder={t('usernamePlaceholder')}
                value={authForm.username}
                onChange={(e) => onUpdateAuthForm({ username: e.target.value })}
              />
            </div>

            {isReg && (
              <div className="field">
                <label className="field-label" htmlFor="auth-displayname">
                  {t('displayName')}
                </label>
                <input
                  id="auth-displayname"
                  className="text-input"
                  type="text"
                  placeholder={t('displayNamePlaceholder')}
                  value={authForm.displayName}
                  onChange={(e) => onUpdateAuthForm({ displayName: e.target.value })}
                />
              </div>
            )}

            <div className="field">
              <label className="field-label" htmlFor="auth-password">
                {t('password')}
              </label>
              <div className="input-row">
                <input
                  id="auth-password"
                  className="text-input"
                  type={authForm.showPassword ? 'text' : 'password'}
                  autoComplete={isReg ? 'new-password' : 'current-password'}
                  value={authForm.password}
                  onChange={(e) => onUpdateAuthForm({ password: e.target.value })}
                />
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => onUpdateAuthForm({ showPassword: !authForm.showPassword })}
                >
                  {authForm.showPassword ? t('hide') : t('show')}
                </button>
              </div>
            </div>

            {authForm.error && <div className="notice error">{authForm.error}</div>}

            <div className="actions-start">
              <button type="submit" className="btn btn-primary" disabled={authForm.busy}>
                {authForm.busy
                  ? isReg
                    ? t('creatingAccount')
                    : t('signingIn')
                  : isReg
                    ? t('createAccount')
                    : t('signIn')}
              </button>
            </div>
          </form>
        </div>
      </div>
    );
  };

  const renderMainContent = () => {
    if (section === 'devices') {
      if (!user) return renderAuthView();
      return (
        <div className="calm-stage">
          <div className="calm-block">
            <div className="calm-head-row">
              <h1 className="calm-title">{t('titleMyDevices')}</h1>
              {signedIn && (
                <button
                  type="button"
                  className="icon-ghost-btn"
                  title={t('refreshMyDevices')}
                  aria-label={t('refreshMyDevices')}
                  onClick={onRefreshDevices}
                >
                  <RefreshIcon />
                </button>
              )}
            </div>

            {devicesError && <div className="notice error">{devicesError}</div>}

            {devices.length === 0 ? (
              <div className="flat-empty">
                <div className="flat-empty-title">{t('noDevicesYet')}</div>
                <div className="field-hint">{t('noDevicesHint')}</div>
              </div>
            ) : (
              <div className="device-list">
                {devices.map((d) => {
                  const canConnect =
                    d.online && d.sharing && !!(d.host_address && d.host_address.trim());
                  const dotCls = !d.online ? 'offline' : d.sharing ? 'sharing' : 'online';
                  const addr = (d.host_address || '').trim() || t('noAddressReported');
                  return (
                    <div key={d.device_id} className="device-row">
                      <button
                        type="button"
                        className="device-row-main"
                        onClick={() => onSelectSection('device-detail', d.device_id)}
                      >
                        <span className={`status-dot ${dotCls}`} />
                        <span className="device-row-text">
                          <span className="device-row-title">{d.name}</span>
                          <span className="device-row-sub">
                            {formatPlatformName(d.platform)} · {addr}
                          </span>
                        </span>
                      </button>
                      <button
                        type="button"
                        className="btn btn-primary btn-sm"
                        disabled={!canConnect}
                        onClick={() => onConnectDevice(d)}
                      >
                        {t('connectBtn')}
                      </button>
                    </div>
                  );
                })}
              </div>
            )}

            {devices.length > 0 && renderAdvancedOptions('devices')}
          </div>
        </div>
      );
    }

    if (section === 'device-detail' && selectedDevice) {
      const dev = selectedDevice;
      const canConnect =
        dev.online && dev.sharing && !!(dev.host_address && dev.host_address.trim());
      const statusCls = !dev.online ? 'offline' : dev.sharing ? 'sharing' : 'online';
      const statusLabel = !dev.online
        ? t('statusOffline')
        : dev.sharing
          ? t('statusSharing')
          : t('statusOnline');
      const rawAddr = (dev.host_address || '').trim();
      const platformLabel = formatPlatformName(dev.platform);
      const disp = (dev.display_label || '').trim();
      let disabledReason = '';
      if (!dev.online) disabledReason = t('errDeviceOffline');
      else if (!dev.sharing) disabledReason = t('errDeviceNotSharing');
      else if (!rawAddr) disabledReason = t('errDeviceNoAddress');

      return (
        <div className="calm-stage">
          <div className="calm-block">
            <div className="detail-header">
              <div className="detail-title-row">
                <h1 className="detail-title">{dev.name}</h1>
                <span className={`detail-status ${statusCls}`}>• {statusLabel}</span>
                {dev.sharing && dev.view_only && (
                  <span className="detail-status-note">· {t('viewOnly')}</span>
                )}
              </div>

              {rawAddr ? (
                <button
                  type="button"
                  className={`detail-meta-btn ${copiedAddr ? 'copied' : ''}`}
                  title={copiedAddr ? t('debugCopied') : t('address')}
                  onClick={() => handleCopyAddress(rawAddr)}
                >
                  <span>
                    {platformLabel} · <span className="mono">{rawAddr}</span>
                  </span>
                  {copiedAddr && <span className="detail-copied">{t('debugCopied')}</span>}
                </button>
              ) : (
                <div className="detail-meta-static">
                  {platformLabel} · {t('noAddressReported')}
                </div>
              )}

              {dev.sharing && (
                <div className="detail-display-line">
                  {disp || t('activeSharingSession')}
                </div>
              )}
            </div>

            <div className="detail-actions">
              <button
                type="button"
                className="btn btn-primary"
                disabled={!canConnect}
                onClick={() => onConnectDevice(dev)}
              >
                {t('connectBtn')}
              </button>
              <button
                type="button"
                className="btn-text-danger"
                onClick={() => onDeleteDevice(dev.device_id)}
              >
                {t('remove')}
              </button>
              {signedIn && (
                <button
                  type="button"
                  className="icon-ghost-btn"
                  title={t('refreshMyDevices')}
                  aria-label={t('refreshMyDevices')}
                  onClick={onRefreshDevices}
                >
                  <RefreshIcon />
                </button>
              )}
            </div>

            {disabledReason && <div className="notice muted">{disabledReason}</div>}
            {devicesError && <div className="notice error">{devicesError}</div>}

            {renderAdvancedOptions('device')}
          </div>
        </div>
      );
    }

    if (section === 'account') {
      if (!user) return renderAuthView();
      const displayName = (user.display_name || '').trim();
      const hasDistinctDisplay = !!displayName && displayName !== user.username;
      return (
        <div className="calm-stage">
          <div className="calm-block">
            <div className="detail-header">
              <div className="detail-title-row">
                <h1 className="detail-title">
                  {hasDistinctDisplay ? displayName : `@${user.username}`}
                </h1>
                <span className="detail-status sharing">• {t('statusOnline')}</span>
              </div>
              {hasDistinctDisplay && (
                <div className="detail-meta-static mono">@{user.username}</div>
              )}
            </div>

            <div className="detail-actions">
              <button type="button" className="btn-text-danger" onClick={onSignOut}>
                {t('signOut')}
              </button>
            </div>
          </div>
        </div>
      );
    }

    // Connect panel (Minimalist card-free form)
    return (
      <div className="calm-stage">
        <div className="calm-block">
          <div className="calm-head">
            <h1 className="calm-title">{t('titleConnectToDevice')}</h1>
          </div>

          {!serverMode && <div className="notice muted">{t('standaloneModeHint')}</div>}

          <form
            className="flat-form"
            onSubmit={(e) => {
              e.preventDefault();
              onSubmitConnect();
            }}
          >
            {serverMode ? (
              <div className="field">
                <label className="field-label" htmlFor="connect-address">
                  {t('hostAddress')}
                </label>
                <input
                  id="connect-address"
                  className="text-input mono"
                  type="text"
                  inputMode="url"
                  autoCapitalize="none"
                  autoCorrect="off"
                  placeholder={t('hostAddressPlaceholder')}
                  value={connectForm.address}
                  onChange={(e) => onUpdateConnectForm({ address: e.target.value })}
                />
              </div>
            ) : (
              <div className="field">
                <span className="field-label">{t('hostAddress')}</span>
                <div className="detail-meta-static mono">
                  {window.location.host || 'localhost'}
                </div>
              </div>
            )}

            <div className="field">
              <label className="field-label" htmlFor="connect-code">
                {t('pairingCode')}
              </label>
              <div className="input-row">
                <input
                  id="connect-code"
                  className="text-input mono"
                  type="text"
                  autoCapitalize="none"
                  autoCorrect="off"
                  spellCheck={false}
                  placeholder={t('pairingCodePlaceholder')}
                  value={connectForm.code}
                  onChange={(e) => onUpdateConnectForm({ code: e.target.value })}
                />
                <button type="button" className="btn btn-secondary" onClick={handlePasteCode}>
                  {t('paste')}
                </button>
              </div>
            </div>

            {renderAdvancedOptions('connect')}

            {connectForm.notice && (
              <div className={`notice ${connectForm.noticeIsError ? 'error' : ''}`}>
                {connectForm.notice}
              </div>
            )}

            <div className="actions-start">
              <button type="submit" className="btn btn-primary">
                {t('connectBtn')}
              </button>
            </div>
          </form>
        </div>
      </div>
    );
  };

  return (
    <div className="home-workspace">
      {/* Desktop / iPad Left Sidebar (200px, >= 768px) */}
      <aside className="sidebar">
        <div className="sidebar-scroll">
          {serverMode && (
            <section className="sidebar-section">
              <div className="sidebar-section-header">
                <button
                  type="button"
                  className="sidebar-section-title"
                  onClick={() => onSelectSection('devices')}
                >
                  {t('myDevices')}
                </button>
                {signedIn && (
                  <button
                    type="button"
                    className="icon-ghost-btn"
                    title={t('refreshMyDevices')}
                    aria-label={t('refreshMyDevices')}
                    onClick={onRefreshDevices}
                  >
                    <RefreshIcon />
                  </button>
                )}
              </div>

              {!signedIn ? (
                <button
                  type="button"
                  className={`sidebar-nav-item ${section === 'account' ? 'active' : ''}`}
                  onClick={() => onSelectSection('account')}
                >
                  <span>{t('signInToSync')}</span>
                </button>
              ) : devices.length === 0 ? (
                <div className="sidebar-empty-hint">{t('noDevicesYet')}</div>
              ) : (
                devices.map((d) => {
                  const active = section === 'device-detail' && selectedDeviceId === d.device_id;
                  const statusKind = !d.online ? 'offline' : d.sharing ? 'sharing' : 'online';
                  return (
                    <button
                      key={d.device_id}
                      type="button"
                      className={`sidebar-device-row ${active ? 'active' : ''}`}
                      onClick={() => onSelectSection('device-detail', d.device_id)}
                    >
                      <span className={`status-dot ${statusKind}`} />
                      <span className={`sidebar-device-name ${d.online ? '' : 'offline'}`}>
                        {d.name}
                      </span>
                    </button>
                  );
                })
              )}
            </section>
          )}

          {serverMode && <div className="sidebar-divider" />}

          <section className="sidebar-section">
            <button
              type="button"
              className={`sidebar-nav-item ${section === 'connect' ? 'active' : ''}`}
              onClick={() => onSelectSection('connect')}
            >
              <span>{t('navConnect')}</span>
            </button>
          </section>
        </div>

        <div className="sidebar-footer">
          {!serverMode ? (
            <div className="sidebar-empty-hint">{t('directHostChip')}</div>
          ) : signedIn && user ? (
            <div className="account-footer-signed">
              <button
                type="button"
                className={`account-footer-handle ${section === 'account' ? 'active' : ''}`}
                onClick={() => onSelectSection('account')}
                title={`@${user.username}`}
              >
                @{user.username}
              </button>
              <button type="button" className="quiet-text-btn" onClick={onSignOut}>
                {t('signOut')}
              </button>
            </div>
          ) : (
            <button
              type="button"
              className={`sidebar-footer-btn ${section === 'account' ? 'active' : ''}`}
              onClick={() => onSelectSection('account')}
            >
              <span>{t('account')}</span>
              <span className="sidebar-footer-action">{t('signIn')}</span>
            </button>
          )}
        </div>
      </aside>

      {/* Main Column */}
      <main className="main-column">
        {/* Phone Segmented Bar (< 768px) */}
        {serverMode && (
          <div className="mobile-nav-wrap">
            <div className="mobile-segment-track">
              <button
                type="button"
                className={`mobile-segment-btn ${section === 'devices' || section === 'device-detail' ? 'active' : ''}`}
                onClick={() => onSelectSection('devices')}
              >
                {t('myDevices')}
              </button>
              <button
                type="button"
                className={`mobile-segment-btn ${section === 'connect' ? 'active' : ''}`}
                onClick={() => onSelectSection('connect')}
              >
                {t('navConnect')}
              </button>
              <button
                type="button"
                className={`mobile-segment-btn ${section === 'account' ? 'active' : ''}`}
                onClick={() => onSelectSection('account')}
              >
                {t('navAccount')}
              </button>
            </div>
          </div>
        )}

        <div className="main-scroll">{renderMainContent()}</div>
      </main>
    </div>
  );
};
