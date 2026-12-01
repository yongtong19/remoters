import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AccountUser,
  DeviceRecord,
  HostControlSnapshot,
  ServerToHostCommand,
  formatPlatformName,
  isOwnedDevice,
  sendDeviceCommand,
} from '../api';
import { StringKey } from '../i18n';
import {
  PairingQrPayload,
  copyQrDataUrlToClipboard,
  decodeQrFromImageSource,
  encodePairingUri,
  parsePairingUri,
  renderPairingQrDataUrl,
} from '../qr';
import {
  CodecChoice,
  ResolutionPreset,
  computeNativeLandscapeSize,
} from '../webrtc/protocol';
import { AccountSecurityView } from './AccountSecurityView';
import { AuditLogView } from './AuditLogView';
import { ConfirmDialog } from './ConfirmDialog';
import {
  DeviceSettingsModal,
  DeviceSharesModal,
  GuestInvitesModal,
  WolModal,
} from './DeviceModals';
import { QrScannerModal } from './QrScannerModal';

export type HomeSection = 'devices' | 'connect' | 'audit' | 'account' | 'device-detail';

export function platformCode(platform: string): 'WIN' | 'MAC' | 'LNX' {
  const lower = (platform || '').toLowerCase();
  if (lower.includes('win')) return 'WIN';
  if (lower.includes('mac') || lower.includes('darwin')) return 'MAC';
  return 'LNX';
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
  totpCode: string;
  totpRequired: boolean;
  inviteCode: string;
  showPassword: boolean;
  busy: boolean;
  error: string;
}

interface HomeWorkspaceProps {
  t: (key: StringKey) => string;
  serverMode: boolean;
  registrationMode: string;
  relayEnabled: boolean;
  relayMode: string;
  relayAddr: string | null;
  section: HomeSection;
  selectedDeviceId: string | null;
  token: string;
  authHydrating: boolean;
  user: AccountUser | null;
  devices: DeviceRecord[];
  devicesError: string;
  approvalNotice: string;
  connectForm: ConnectFormState;
  authForm: AuthFormState;
  onSelectSection: (section: HomeSection, deviceId?: string | null) => void;
  onRefreshDevices: () => void;
  onRefreshUser: () => Promise<void>;
  onDeviceUpdated: (device: DeviceRecord) => void;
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

type ActiveModal = 'settings' | 'guest-links' | 'shares' | 'wol' | null;

function groupDevices(
  list: DeviceRecord[],
  ungroupedLabel: string
): { group: string; hasExplicitGroups: boolean; items: DeviceRecord[] }[] {
  const hasAnyGroup = list.some((d) => Boolean(d.group_name && d.group_name.trim()));
  if (!hasAnyGroup) {
    return [{ group: '', hasExplicitGroups: false, items: list }];
  }
  const map = new Map<string, DeviceRecord[]>();
  const ungrouped: DeviceRecord[] = [];
  for (const d of list) {
    const g = (d.group_name || '').trim();
    if (!g) {
      ungrouped.push(d);
    } else {
      const bucket = map.get(g) || [];
      bucket.push(d);
      map.set(g, bucket);
    }
  }
  const sortedNames = Array.from(map.keys()).sort((a, b) => a.localeCompare(b));
  const out = sortedNames.map((g) => ({
    group: g,
    hasExplicitGroups: true,
    items: map.get(g) || [],
  }));
  if (ungrouped.length > 0) {
    out.push({
      group: ungroupedLabel,
      hasExplicitGroups: true,
      items: ungrouped,
    });
  }
  return out;
}

export const HomeWorkspace: React.FC<HomeWorkspaceProps> = ({
  t,
  serverMode,
  registrationMode,
  relayEnabled,
  relayMode,
  relayAddr,
  section,
  selectedDeviceId,
  token,
  authHydrating,
  user,
  devices,
  devicesError,
  approvalNotice,
  connectForm,
  authForm,
  onSelectSection,
  onRefreshDevices,
  onRefreshUser,
  onDeviceUpdated,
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
  const [copiedIroh, setCopiedIroh] = useState(false);
  const [statusFilter, setStatusFilter] = useState<'all' | 'online'>('all');
  const [activeModal, setActiveModal] = useState<ActiveModal>(null);
  const [wolTargetDevice, setWolTargetDevice] = useState<DeviceRecord | null>(null);
  const [confirmRemoveDevice, setConfirmRemoveDevice] = useState<DeviceRecord | null>(null);
  const [confirmDisconnectPeerDevice, setConfirmDisconnectPeerDevice] =
    useState<DeviceRecord | null>(null);
  const [cmdBusy, setCmdBusy] = useState<string | null>(null);
  const [cmdNotice, setCmdNotice] = useState<{ text: string; isError: boolean } | null>(null);
  const [liveSnapshots, setLiveSnapshots] = useState<Record<string, HostControlSnapshot>>({});
  const [qrScannerOpen, setQrScannerOpen] = useState(false);
  const [qrBusy, setQrBusy] = useState(false);
  const [showPairingQr, setShowPairingQr] = useState(true);
  const [pairingQrDataUrl, setPairingQrDataUrl] = useState('');
  const [copiedQr, setCopiedQr] = useState(false);
  const qrFileInputRef = useRef<HTMLInputElement | null>(null);
  const connectPanelRef = useRef<HTMLDivElement | null>(null);

  const signedIn = serverMode && !!user;
  const selectedDevice =
    section === 'device-detail'
      ? devices.find((d) => d.device_id === selectedDeviceId) || null
      : null;

  const selectedSharingAddr = (selectedDevice?.host_address || '').trim();
  const selectedSharingCode = (selectedDevice?.pairing_code || '').trim();
  const hasSelectedSharingQr = Boolean(
    selectedDevice?.sharing && selectedSharingAddr && selectedSharingCode
  );

  useEffect(() => {
    setCopiedAddr(false);
    setCopiedIroh(false);
    setCopiedQr(false);
    setCmdNotice(null);
    setActiveModal(null);
    setConfirmRemoveDevice(null);
    setConfirmDisconnectPeerDevice(null);
  }, [selectedDeviceId]);

  useEffect(() => {
    setCopiedQr(false);
    if (!hasSelectedSharingQr) {
      setPairingQrDataUrl('');
      return;
    }
    let cancelled = false;
    void renderPairingQrDataUrl(selectedSharingAddr, selectedSharingCode)
      .then((url) => {
        if (!cancelled) setPairingQrDataUrl(url);
      })
      .catch(() => {
        if (!cancelled) setPairingQrDataUrl('');
      });
    return () => {
      cancelled = true;
    };
  }, [hasSelectedSharingQr, selectedSharingAddr, selectedSharingCode]);

  const filteredDevices = useMemo(() => {
    if (statusFilter === 'online') return devices.filter((d) => d.online);
    return devices;
  }, [devices, statusFilter]);

  const groupedDashboard = useMemo(
    () => groupDevices(filteredDevices, t('ungrouped')),
    [filteredDevices, t]
  );

  const groupedSidebar = useMemo(
    () => groupDevices(devices, t('ungrouped')),
    [devices, t]
  );

  const handleCopyAddress = (addr: string) => {
    navigator.clipboard
      ?.writeText(addr)
      .then(() => {
        setCopiedAddr(true);
        window.setTimeout(() => setCopiedAddr(false), 1500);
      })
      .catch(() => {});
  };

  const handleCopyIrohId = (endpointId: string) => {
    navigator.clipboard
      ?.writeText(endpointId)
      .then(() => {
        setCopiedIroh(true);
        window.setTimeout(() => setCopiedIroh(false), 1500);
      })
      .catch(() => {});
  };

  const shortenEndpointId = (id: string) => {
    const clean = id.trim();
    if (clean.length <= 20) return clean;
    return `${clean.slice(0, 10)}…${clean.slice(-8)}`;
  };

  const handleRunCommand = async (
    dev: DeviceRecord,
    cmdKey: string,
    command: ServerToHostCommand,
    successFallback: string
  ) => {
    if (!token) return;
    setCmdBusy(cmdKey);
    setCmdNotice(null);
    try {
      const res = await sendDeviceCommand(token, dev.device_id, command);
      if (res.snapshot) {
        const snap = res.snapshot;
        setLiveSnapshots((prev) => ({ ...prev, [dev.device_id]: snap }));
        onDeviceUpdated({
          ...dev,
          sharing: snap.sharing,
          view_only: snap.view_only,
          host_address: snap.host_address ?? dev.host_address,
          pairing_code: snap.pairing_code ?? dev.pairing_code,
          display_label: snap.display_label || dev.display_label,
          metrics: snap.metrics ?? dev.metrics,
        });
      }
      setCmdNotice({
        text: res.message || successFallback,
        isError: !res.ok,
      });
      onRefreshDevices();
    } catch (err) {
      setCmdNotice({
        text: err instanceof Error ? err.message : String(err),
        isError: true,
      });
    } finally {
      setCmdBusy(null);
    }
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

  const renderTelemetryChips = (d: DeviceRecord, compact = false) => {
    const snap = liveSnapshots[d.device_id];
    const metrics = snap?.metrics ?? d.metrics;
    const viewers = snap?.active_viewers ?? metrics?.viewer_count;
    const chips: { key: string; label: string; cls?: string }[] = [];

    if (d.online) {
      chips.push({
        key: 'status',
        label: d.sharing ? t('statusSharing') : t('statusOnline'),
        cls: d.sharing ? 'online' : '',
      });
    } else {
      chips.push({ key: 'status', label: t('statusOffline') });
    }

    if (metrics?.encoder) {
      chips.push({ key: 'enc', label: metrics.encoder });
    }
    if (metrics?.cpu_percent != null) {
      chips.push({
        key: 'cpu',
        label: `${t('telemetryCpu')} ${Math.round(metrics.cpu_percent)}%`,
      });
    }
    if (metrics?.memory_mb != null) {
      const ramLabel =
        metrics.memory_mb >= 1024
          ? `${(metrics.memory_mb / 1024).toFixed(1)} GB`
          : `${metrics.memory_mb} MB`;
      chips.push({ key: 'ram', label: `${t('telemetryRam')} ${ramLabel}` });
    }
    if (viewers != null && (d.sharing || viewers > 0)) {
      chips.push({ key: 'viewers', label: `${t('telemetryViewers')} ${viewers}` });
    }
    if (d.control_connected) {
      chips.push({ key: 'ctrl', label: t('badgeLiveControl'), cls: 'online' });
    }
    const hasIrohEndpoint = Boolean(d.iroh_endpoint_id && d.iroh_endpoint_id.trim());
    const effectiveRelayUrl = (d.iroh_relay_url || relayAddr || '').trim();
    const isIrohRelay = relayMode === 'iroh' || hasIrohEndpoint || Boolean(d.iroh_relay_url);
    if (hasIrohEndpoint) {
      chips.push({
        key: 'iroh-p2p',
        label: t('badgeIrohP2p'),
        cls: d.online ? 'online' : '',
      });
    }
    if (relayEnabled || Boolean(d.iroh_relay_url)) {
      const relayLabel = isIrohRelay ? t('badgeIrohRelay') : t('badgeRelayReady');
      if (!compact) {
        chips.push({
          key: 'relay',
          label: effectiveRelayUrl ? `${relayLabel} · ${effectiveRelayUrl}` : relayLabel,
        });
      } else if (d.online) {
        chips.push({ key: 'relay', label: relayLabel });
      }
    }

    return (
      <div className="telemetry-strip">
        {chips.map((c) => (
          <span key={c.key} className={`telemetry-chip ${c.cls || ''}`}>
            {c.label}
          </span>
        ))}
      </div>
    );
  };

  const renderOwnershipBadges = (d: DeviceRecord) => {
    const owned = isOwnedDevice(d);
    return (
      <span className="device-badges">
        {owned ? (
          <span className="meta-chip strong">{t('badgeOwner')}</span>
        ) : (
          <span className="meta-chip">
            {t('badgeSharedBy')} {d.owner_username ? `@${d.owner_username}` : '—'}
          </span>
        )}
        <span className="meta-chip">{d.view_only ? t('viewOnly') : t('fullControl')}</span>
        {d.require_approval && (
          <span className="meta-chip">{t('badgeApprovalRequired')}</span>
        )}
      </span>
    );
  };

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

  const applyDecodedPairingPayload = useCallback(
    (payload: PairingQrPayload) => {
      const patch: Partial<ConnectFormState> = {
        code: payload.code,
        notice:
          serverMode && payload.address ? t('qrDecodedNotice') : t('qrDecodedCodeOnlyNotice'),
        noticeIsError: false,
      };
      if (serverMode && payload.address) {
        patch.address = payload.address;
      }
      onUpdateConnectForm(patch);
    },
    [onUpdateConnectForm, serverMode, t]
  );

  const decodeAndApplyQrBlob = useCallback(
    async (blob: Blob) => {
      setQrBusy(true);
      try {
        const decoded = await decodeQrFromImageSource(blob);
        if (!decoded) {
          onUpdateConnectForm({ notice: t('errQrNotFound'), noticeIsError: true });
          return;
        }
        const parsed = parsePairingUri(decoded);
        if (!parsed) {
          onUpdateConnectForm({ notice: t('errQrInvalid'), noticeIsError: true });
          return;
        }
        applyDecodedPairingPayload(parsed);
      } catch {
        onUpdateConnectForm({ notice: t('errQrImageRead'), noticeIsError: true });
      } finally {
        setQrBusy(false);
      }
    },
    [applyDecodedPairingPayload, onUpdateConnectForm, t]
  );

  const handleClipboardDataPaste = useCallback(
    (data: DataTransfer | null, preventDefault: () => void) => {
      if (!data) return;
      const items = Array.from(data.items || []);
      for (const item of items) {
        if (item.kind === 'file' && item.type.startsWith('image/')) {
          const file = item.getAsFile();
          if (file) {
            preventDefault();
            void decodeAndApplyQrBlob(file);
            return;
          }
        }
      }
      const files = Array.from(data.files || []);
      const imgFile = files.find((f) => f.type.startsWith('image/'));
      if (imgFile) {
        preventDefault();
        void decodeAndApplyQrBlob(imgFile);
        return;
      }
      const text = data.getData('text/plain') || '';
      const parsed = parsePairingUri(text);
      if (parsed) {
        preventDefault();
        applyDecodedPairingPayload(parsed);
      }
    },
    [applyDecodedPairingPayload, decodeAndApplyQrBlob]
  );

  useEffect(() => {
    if (section !== 'connect' || qrScannerOpen) return;
    const onWindowPaste = (e: ClipboardEvent) => {
      if (e.defaultPrevented) return;
      const target = e.target as Node | null;
      if (target && connectPanelRef.current?.contains(target)) return;
      handleClipboardDataPaste(e.clipboardData, () => e.preventDefault());
    };
    window.addEventListener('paste', onWindowPaste);
    return () => window.removeEventListener('paste', onWindowPaste);
  }, [section, qrScannerOpen, handleClipboardDataPaste]);

  const handlePasteCode = async () => {
    try {
      const text = await navigator.clipboard.readText();
      const parsed = parsePairingUri(text || '');
      if (parsed) {
        applyDecodedPairingPayload(parsed);
        return;
      }
      onUpdateConnectForm({ code: (text || '').trim(), notice: '', noticeIsError: false });
    } catch {
      onUpdateConnectForm({ notice: t('errClipboardDenied'), noticeIsError: true });
    }
  };

  const handlePasteQr = async () => {
    if (!navigator.clipboard) {
      onUpdateConnectForm({ notice: t('errClipboardDenied'), noticeIsError: true });
      return;
    }

    if (typeof navigator.clipboard.read === 'function') {
      try {
        const items = await navigator.clipboard.read();
        for (const item of items) {
          const imgType = item.types.find((type) => type.startsWith('image/'));
          if (imgType) {
            const blob = await item.getType(imgType);
            await decodeAndApplyQrBlob(blob);
            return;
          }
        }
        for (const item of items) {
          if (item.types.includes('text/plain')) {
            const blob = await item.getType('text/plain');
            const text = await blob.text();
            const parsed = parsePairingUri(text);
            if (parsed) {
              applyDecodedPairingPayload(parsed);
            } else if (text.trim()) {
              onUpdateConnectForm({ notice: t('errQrInvalid'), noticeIsError: true });
            } else {
              onUpdateConnectForm({ notice: t('errQrNotFound'), noticeIsError: true });
            }
            return;
          }
        }
        onUpdateConnectForm({ notice: t('errQrNotFound'), noticeIsError: true });
        return;
      } catch (err) {
        if (err instanceof DOMException && err.name === 'NotAllowedError') {
          onUpdateConnectForm({ notice: t('errClipboardDenied'), noticeIsError: true });
          return;
        }
        // Fall through to readText() when clipboard.read() is unsupported
      }
    }

    try {
      const text = await navigator.clipboard.readText();
      const parsed = parsePairingUri(text || '');
      if (parsed) {
        applyDecodedPairingPayload(parsed);
      } else if ((text || '').trim()) {
        onUpdateConnectForm({ notice: t('errQrInvalid'), noticeIsError: true });
      } else {
        onUpdateConnectForm({ notice: t('errQrNotFound'), noticeIsError: true });
      }
    } catch {
      onUpdateConnectForm({ notice: t('errClipboardDenied'), noticeIsError: true });
    }
  };

  const handleUploadQrFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = '';
    if (!file) return;
    await decodeAndApplyQrBlob(file);
  };

  const handleCopyPairingQr = async (addr: string, code: string) => {
    if (!pairingQrDataUrl) return;
    try {
      await copyQrDataUrlToClipboard(pairingQrDataUrl, encodePairingUri(addr, code));
      setCopiedQr(true);
      window.setTimeout(() => setCopiedQr(false), 1500);
    } catch {
      setCmdNotice({ text: t('errClipboardDenied'), isError: true });
    }
  };

  const renderAuthView = () => {
    const isReg = authForm.mode === 'register';
    const regClosed = registrationMode === 'closed';
    const regInviteRequired = registrationMode === 'invite';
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
              onClick={() =>
                onUpdateAuthForm({ mode: 'signin', error: '', totpRequired: false, totpCode: '' })
              }
            >
              {t('signIn')}
            </button>
            <button
              type="button"
              className={`seg-btn ${isReg ? 'active' : ''}`}
              disabled={authForm.busy}
              onClick={() =>
                onUpdateAuthForm({ mode: 'register', error: '', totpRequired: false, totpCode: '' })
              }
            >
              {t('createAccount')}
            </button>
          </div>

          {isReg && regClosed && <div className="notice error">{t('registrationClosedHint')}</div>}
          {isReg && regInviteRequired && (
            <div className="notice">{t('registrationInviteHint')}</div>
          )}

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

            {!isReg && authForm.totpRequired && (
              <div className="field">
                <label className="field-label" htmlFor="auth-totp">
                  {t('totpCode')}
                </label>
                <input
                  id="auth-totp"
                  className="text-input mono totp-input"
                  type="text"
                  inputMode="numeric"
                  autoComplete="one-time-code"
                  maxLength={8}
                  autoFocus
                  placeholder={t('totpCodePlaceholder')}
                  value={authForm.totpCode}
                  onChange={(e) => onUpdateAuthForm({ totpCode: e.target.value })}
                />
                <div className="field-hint">{t('totpRequiredHint')}</div>
              </div>
            )}

            {isReg && !regClosed && (
              <div className="field">
                <label className="field-label" htmlFor="auth-invite">
                  {t('inviteCode')}
                </label>
                <input
                  id="auth-invite"
                  className="text-input mono"
                  type="text"
                  autoCapitalize="none"
                  autoCorrect="off"
                  placeholder={
                    regInviteRequired
                      ? t('inviteCodeRequiredPlaceholder')
                      : t('inviteCodeOptionalPlaceholder')
                  }
                  value={authForm.inviteCode}
                  onChange={(e) => onUpdateAuthForm({ inviteCode: e.target.value })}
                />
              </div>
            )}

            {authForm.error && <div className="notice error">{authForm.error}</div>}

            <div className="actions-start">
              <button
                type="submit"
                className="btn btn-primary"
                disabled={authForm.busy || (isReg && regClosed)}
              >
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

  const renderAuthHydrating = () => (
    <div className="calm-stage">
      <div className="calm-block">
        <div className="calm-head">
          <h1 className="calm-title">{t('loading')}</h1>
        </div>
      </div>
    </div>
  );

  const renderMainContent = () => {
    if (section === 'devices') {
      if (!user) return authHydrating ? renderAuthHydrating() : renderAuthView();
      return (
        <div className="calm-stage">
          <div className="calm-block wide">
            <div className="calm-head-row">
              <h1 className="calm-title">{t('titleMyDevices')}</h1>
              <div className="head-controls">
                {devices.length > 0 && (
                  <div className="segmented">
                    <button
                      type="button"
                      className={`seg-btn ${statusFilter === 'all' ? 'active' : ''}`}
                      onClick={() => setStatusFilter('all')}
                    >
                      {t('filterAll')} ({devices.length})
                    </button>
                    <button
                      type="button"
                      className={`seg-btn ${statusFilter === 'online' ? 'active' : ''}`}
                      onClick={() => setStatusFilter('online')}
                    >
                      {t('filterOnline')} ({devices.filter((d) => d.online).length})
                    </button>
                  </div>
                )}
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
            </div>

            {approvalNotice && <div className="notice">{approvalNotice}</div>}
            {devicesError && <div className="notice error">{devicesError}</div>}

            {devices.length === 0 ? (
              <div className="flat-empty">
                <div className="flat-empty-title">{t('noDevicesYet')}</div>
                <div className="field-hint">{t('noDevicesHint')}</div>
              </div>
            ) : filteredDevices.length === 0 ? (
              <div className="flat-empty">
                <div className="flat-empty-title">{t('noOnlineDevices')}</div>
                <div className="actions-start" style={{ marginTop: 6 }}>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() => setStatusFilter('all')}
                  >
                    {t('showAllDevices')}
                  </button>
                </div>
              </div>
            ) : (
              <div className="device-groups">
                {groupedDashboard.map((grp) => (
                  <div key={grp.group || '_all'} className="device-group">
                    {grp.hasExplicitGroups && (
                      <div className="device-group-header">
                        <span className="device-group-name">{grp.group}</span>
                        <span className="device-group-count">{grp.items.length}</span>
                      </div>
                    )}
                    <div className="device-list">
                      {grp.items.map((d) => {
                        const owned = isOwnedDevice(d);
                        const canConnect =
                          d.online &&
                          d.sharing &&
                          (Boolean(d.control_connected) ||
                            Boolean(d.host_address && d.host_address.trim()));
                        const canQuickWol = !d.online && owned && Boolean(d.mac_address);
                        const dotCls = !d.online ? 'offline' : d.sharing ? 'sharing' : 'online';
                        const addr = (d.host_address || '').trim() || t('noAddressReported');
                        const tags = d.tags && d.tags.length > 0 ? d.tags : [];
                        return (
                          <div key={d.device_id} className="device-row">
                            <button
                              type="button"
                              className="device-row-main"
                              onClick={() => onSelectSection('device-detail', d.device_id)}
                            >
                              <span className={`status-dot ${dotCls}`} />
                              <span className="device-row-text">
                                <span className="device-row-head">
                                  <span className="device-row-title">{d.name}</span>
                                  {renderOwnershipBadges(d)}
                                </span>
                                <span className="device-row-sub">
                                  {formatPlatformName(d.platform)} ·{' '}
                                  <span className="mono">{addr}</span>
                                  {tags.length > 0 ? ` · #${tags.join(' #')}` : ''}
                                </span>
                                {renderTelemetryChips(d, true)}
                              </span>
                            </button>
                            <div className="device-row-actions">
                              {canQuickWol ? (
                                <button
                                  type="button"
                                  className="btn btn-secondary btn-sm"
                                  onClick={() => {
                                    setWolTargetDevice(d);
                                    setActiveModal('wol');
                                  }}
                                >
                                  {t('actionWol')}
                                </button>
                              ) : (
                                <button
                                  type="button"
                                  className="btn btn-primary btn-sm"
                                  disabled={!canConnect}
                                  onClick={() => onConnectDevice(d)}
                                >
                                  {t('connectBtn')}
                                </button>
                              )}
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                ))}
              </div>
            )}

            {devices.length > 0 && renderAdvancedOptions('devices')}
          </div>
        </div>
      );
    }

    if (section === 'device-detail' && selectedDevice) {
      const dev = selectedDevice;
      const owned = isOwnedDevice(dev);
      const snap = liveSnapshots[dev.device_id];
      const privacyOn = Boolean(snap?.privacy_screen);
      const canConnect =
        dev.online &&
        dev.sharing &&
        (Boolean(dev.control_connected) || Boolean(dev.host_address && dev.host_address.trim()));
      const statusCls = !dev.online ? 'offline' : dev.sharing ? 'sharing' : 'online';
      const statusLabel = !dev.online
        ? t('statusOffline')
        : dev.sharing
          ? t('statusSharing')
          : t('statusOnline');
      const rawAddr = (dev.host_address || '').trim();
      const platformLabel = formatPlatformName(dev.platform);
      const disp = (dev.display_label || '').trim();
      const ctrlReady = Boolean(dev.online && dev.control_connected);
      let disabledReason = '';
      if (!dev.online) disabledReason = t('errDeviceOffline');
      else if (!dev.sharing) disabledReason = t('errDeviceNotSharing');
      else if (!rawAddr && !dev.control_connected) disabledReason = t('errDeviceNoAddress');

      return (
        <div className="calm-stage">
          <div className="calm-block wide">
            <button
              type="button"
              className="mobile-back-btn"
              onClick={() => onSelectSection('devices')}
            >
              ← {t('myDevices')}
            </button>

            <div className="detail-header">
              <div className="detail-title-row">
                <h1 className="detail-title">{dev.name}</h1>
                <span className={`detail-status ${statusCls}`}>• {statusLabel}</span>
              </div>

              <div className="detail-badge-line">
                {renderOwnershipBadges(dev)}
                {dev.group_name && <span className="meta-chip">{dev.group_name}</span>}
                {(dev.tags || []).map((tag) => (
                  <span key={tag} className="meta-chip mono">
                    #{tag}
                  </span>
                ))}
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
                    {dev.mac_address ? (
                      <>
                        {' '}
                        · MAC <span className="mono">{dev.mac_address}</span>
                      </>
                    ) : null}
                  </span>
                  {copiedAddr && <span className="detail-copied">{t('debugCopied')}</span>}
                </button>
              ) : (
                <div className="detail-meta-static">
                  {platformLabel} · {t('noAddressReported')}
                  {dev.mac_address ? (
                    <>
                      {' '}
                      · MAC <span className="mono">{dev.mac_address}</span>
                    </>
                  ) : null}
                </div>
              )}

              {dev.iroh_endpoint_id && dev.iroh_endpoint_id.trim() && (
                <button
                  type="button"
                  className={`detail-meta-btn ${copiedIroh ? 'copied' : ''}`}
                  title={dev.iroh_endpoint_id}
                  onClick={() => handleCopyIrohId(dev.iroh_endpoint_id!)}
                >
                  <span>
                    {t('irohEndpointLabel')} ·{' '}
                    <span className="mono">{shortenEndpointId(dev.iroh_endpoint_id)}</span>
                  </span>
                  {copiedIroh && <span className="detail-copied">{t('debugCopied')}</span>}
                </button>
              )}

              {dev.sharing && (
                <div className="detail-display-line">
                  {disp || t('activeSharingSession')}
                </div>
              )}

              {renderTelemetryChips(dev, false)}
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
              {owned && (
                <>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => setActiveModal('guest-links')}
                  >
                    {t('actionGuestLinks')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => setActiveModal('shares')}
                  >
                    {t('actionShareAccess')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => setActiveModal('settings')}
                  >
                    {t('actionDeviceSettings')}
                  </button>
                  <button
                    type="button"
                    className="btn-text-danger"
                    onClick={() => setConfirmRemoveDevice(dev)}
                  >
                    {t('remove')}
                  </button>
                </>
              )}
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

            {approvalNotice && <div className="notice">{approvalNotice}</div>}
            {disabledReason && <div className="notice muted">{disabledReason}</div>}
            {devicesError && <div className="notice error">{devicesError}</div>}

            {hasSelectedSharingQr && (
              <div className="pairing-qr-card">
                <div className="pairing-qr-head">
                  <div className="pairing-qr-head-text">
                    <span className="section-mini-head">{t('pairingQrTitle')}</span>
                    <span className="field-hint">{t('pairingQrHint')}</span>
                  </div>
                  <div className="pairing-qr-head-actions">
                    {showPairingQr && pairingQrDataUrl && (
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        onClick={() =>
                          void handleCopyPairingQr(selectedSharingAddr, selectedSharingCode)
                        }
                      >
                        {copiedQr ? t('qrCopied') : t('copyQr')}
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      aria-expanded={showPairingQr}
                      onClick={() => setShowPairingQr((v) => !v)}
                    >
                      {showPairingQr ? t('hideQr') : t('showQr')}
                    </button>
                  </div>
                </div>
                {showPairingQr && pairingQrDataUrl && (
                  <div className="pairing-qr-body">
                    <div className="pairing-qr-wrap">
                      <img
                        className="pairing-qr-img"
                        src={pairingQrDataUrl}
                        alt={t('pairingQrTitle')}
                      />
                    </div>
                    <div className="pairing-qr-meta">
                      <div className="pairing-qr-kv">
                        <span className="field-label">{t('hostAddress')}</span>
                        <span className="mono pairing-qr-value">{selectedSharingAddr}</span>
                      </div>
                      <div className="pairing-qr-kv">
                        <span className="field-label">{t('pairingCode')}</span>
                        <span className="mono pairing-qr-value">{selectedSharingCode}</span>
                      </div>
                    </div>
                  </div>
                )}
                {!owned && cmdNotice && (
                  <div className={`notice ${cmdNotice.isError ? 'error' : ''}`}>
                    {cmdNotice.text}
                  </div>
                )}
              </div>
            )}

            {owned && (
              <div className="control-panel">
                <div className="section-mini-head">{t('remoteControls')}</div>
                {!ctrlReady && (
                  <div className="field-hint">{t('remoteControlsOfflineHint')}</div>
                )}

                <div className="control-action-grid">
                  {dev.sharing ? (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      disabled={!ctrlReady || cmdBusy !== null}
                      onClick={() =>
                        void handleRunCommand(
                          dev,
                          'stop_share',
                          { type: 'stop_share' },
                          t('commandSentOk')
                        )
                      }
                    >
                      {t('actionStopShare')}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      disabled={!ctrlReady || cmdBusy !== null}
                      onClick={() =>
                        void handleRunCommand(
                          dev,
                          'start_share',
                          { type: 'start_share', view_only: dev.view_only },
                          t('commandSentOk')
                        )
                      }
                    >
                      {t('actionStartShare')}
                    </button>
                  )}

                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={!ctrlReady || cmdBusy !== null}
                    onClick={() =>
                      void handleRunCommand(
                        dev,
                        'rotate',
                        { type: 'rotate_pairing_code' },
                        t('codeRotatedOk')
                      )
                    }
                  >
                    {t('actionRotateCode')}
                  </button>

                  <button
                    type="button"
                    className={`btn btn-secondary btn-sm ${privacyOn ? 'btn-active-outline' : ''}`}
                    disabled={!ctrlReady || cmdBusy !== null}
                    onClick={() =>
                      void handleRunCommand(
                        dev,
                        'privacy',
                        { type: 'set_privacy_screen', enabled: !privacyOn },
                        t('commandSentOk')
                      )
                    }
                  >
                    {t('actionPrivacyScreen')}: {privacyOn ? t('privacyOn') : t('privacyOff')}
                  </button>

                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={!ctrlReady || cmdBusy !== null}
                    onClick={() =>
                      void handleRunCommand(
                        dev,
                        'ctrl_mode',
                        { type: 'set_control_mode', view_only: !dev.view_only },
                        t('commandSentOk')
                      )
                    }
                  >
                    {t('actionControlMode')}: {dev.view_only ? t('viewOnly') : t('fullControl')}
                  </button>

                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={!ctrlReady || cmdBusy !== null}
                    onClick={() => setConfirmDisconnectPeerDevice(dev)}
                  >
                    {t('actionDisconnectPeer')}
                  </button>

                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={cmdBusy !== null}
                    onClick={() => {
                      setWolTargetDevice(dev);
                      setActiveModal('wol');
                    }}
                  >
                    {t('actionWol')}
                  </button>
                </div>

                {cmdNotice && (
                  <div className={`notice ${cmdNotice.isError ? 'error' : ''}`}>
                    {cmdNotice.text}
                  </div>
                )}
              </div>
            )}

            {renderAdvancedOptions('device')}
          </div>
        </div>
      );
    }

    if (section === 'audit') {
      if (!user || !token) return authHydrating ? renderAuthHydrating() : renderAuthView();
      return <AuditLogView t={t} token={token} devices={devices} />;
    }

    if (section === 'account') {
      if (!user || !token) return authHydrating ? renderAuthHydrating() : renderAuthView();
      return (
        <AccountSecurityView
          t={t}
          token={token}
          user={user}
          registrationMode={registrationMode}
          onRefreshUser={onRefreshUser}
          onSignOut={onSignOut}
        />
      );
    }

    // Connect panel (Minimalist card-free form)
    return (
      <div className="calm-stage">
        <div
          ref={connectPanelRef}
          className="calm-block"
          onPaste={(e) => handleClipboardDataPaste(e.clipboardData, () => e.preventDefault())}
        >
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

            <div className="field">
              <span className="field-label">{t('qrSectionLabel')}</span>
              <div className="qr-action-row">
                <button
                  type="button"
                  className="btn btn-secondary btn-sm"
                  disabled={qrBusy}
                  onClick={() => void handlePasteQr()}
                >
                  {t('qrPasteBtn')}
                </button>
                <button
                  type="button"
                  className="btn btn-secondary btn-sm"
                  disabled={qrBusy}
                  onClick={() => qrFileInputRef.current?.click()}
                >
                  {t('qrUploadBtn')}
                </button>
                <button
                  type="button"
                  className="btn btn-secondary btn-sm"
                  disabled={qrBusy}
                  onClick={() => setQrScannerOpen(true)}
                >
                  {t('qrScanBtn')}
                </button>
                <input
                  ref={qrFileInputRef}
                  type="file"
                  accept="image/*"
                  className="sr-only-file-input"
                  onChange={(e) => void handleUploadQrFile(e)}
                />
              </div>
              <div className="field-hint">{t('qrPasteHint')}</div>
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
                groupedSidebar.map((grp) => (
                  <React.Fragment key={grp.group || '_all'}>
                    {grp.hasExplicitGroups && (
                      <div className="sidebar-group-label">{grp.group}</div>
                    )}
                    {grp.items.map((d) => {
                      const active = section === 'device-detail' && selectedDeviceId === d.device_id;
                      const statusKind = !d.online ? 'offline' : d.sharing ? 'sharing' : 'online';
                      const shared = !isOwnedDevice(d);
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
                          {shared && <span className="sidebar-shared-dot" title={t('badgeSharedBy')} />}
                        </button>
                      );
                    })}
                  </React.Fragment>
                ))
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
            {signedIn && (
              <>
                <button
                  type="button"
                  className={`sidebar-nav-item ${section === 'audit' ? 'active' : ''}`}
                  onClick={() => onSelectSection('audit')}
                >
                  <span>{t('navAudit')}</span>
                </button>
                <button
                  type="button"
                  className={`sidebar-nav-item ${section === 'account' ? 'active' : ''}`}
                  onClick={() => onSelectSection('account')}
                >
                  <span>{t('navSecurity')}</span>
                </button>
              </>
            )}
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
              {signedIn && (
                <button
                  type="button"
                  className={`mobile-segment-btn ${section === 'audit' ? 'active' : ''}`}
                  onClick={() => onSelectSection('audit')}
                >
                  {t('navAudit')}
                </button>
              )}
              <button
                type="button"
                className={`mobile-segment-btn ${section === 'account' ? 'active' : ''}`}
                onClick={() => onSelectSection('account')}
              >
                {signedIn ? t('navSecurity') : t('navAccount')}
              </button>
            </div>
          </div>
        )}

        <div className="main-scroll">{renderMainContent()}</div>
      </main>

      {/* Modals */}
      {activeModal === 'settings' && selectedDevice && token && (
        <DeviceSettingsModal
          t={t}
          token={token}
          device={selectedDevice}
          onClose={() => setActiveModal(null)}
          onSaved={(updated) => {
            onDeviceUpdated(updated);
            setCmdNotice({ text: t('deviceSavedOk'), isError: false });
          }}
        />
      )}

      {activeModal === 'guest-links' && selectedDevice && token && (
        <GuestInvitesModal
          t={t}
          token={token}
          device={selectedDevice}
          onClose={() => setActiveModal(null)}
        />
      )}

      {activeModal === 'shares' && selectedDevice && token && (
        <DeviceSharesModal
          t={t}
          token={token}
          device={selectedDevice}
          onClose={() => setActiveModal(null)}
        />
      )}

      {activeModal === 'wol' && wolTargetDevice && token && (
        <WolModal
          t={t}
          token={token}
          device={wolTargetDevice}
          allDevices={devices}
          onClose={() => {
            setActiveModal(null);
            setWolTargetDevice(null);
          }}
          onSent={(msg) => setCmdNotice({ text: msg, isError: false })}
        />
      )}

      {qrScannerOpen && (
        <QrScannerModal
          t={t}
          onClose={() => setQrScannerOpen(false)}
          onDecoded={(payload) => {
            setQrScannerOpen(false);
            applyDecodedPairingPayload(payload);
          }}
        />
      )}

      {confirmRemoveDevice && (
        <ConfirmDialog
          title={t('confirmRemoveDeviceTitle')}
          description={`${confirmRemoveDevice.name} — ${t('confirmRemoveDeviceDesc')}`}
          confirmLabel={t('remove')}
          cancelLabel={t('cancel')}
          onCancel={() => setConfirmRemoveDevice(null)}
          onConfirm={() => {
            const targetId = confirmRemoveDevice.device_id;
            setConfirmRemoveDevice(null);
            onDeleteDevice(targetId);
          }}
        />
      )}

      {confirmDisconnectPeerDevice && (
        <ConfirmDialog
          title={t('confirmDisconnectPeerTitle')}
          description={`${confirmDisconnectPeerDevice.name} — ${t('confirmDisconnectPeerDesc')}`}
          confirmLabel={t('actionDisconnectPeer')}
          cancelLabel={t('cancel')}
          busy={cmdBusy === 'disconnect_peer'}
          onCancel={() => setConfirmDisconnectPeerDevice(null)}
          onConfirm={() => {
            const target = confirmDisconnectPeerDevice;
            setConfirmDisconnectPeerDevice(null);
            void handleRunCommand(
              target,
              'disconnect_peer',
              { type: 'disconnect_peer' },
              t('peerDisconnectedOk')
            );
          }}
        />
      )}
    </div>
  );
};
