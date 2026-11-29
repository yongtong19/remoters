import React, { useEffect, useState } from 'react';
import {
  DeviceRecord,
  DeviceShareRecord,
  GuestInviteRecord,
  createDeviceShare,
  createGuestInvite,
  isOwnedDevice,
  listDeviceShares,
  listGuestInvites,
  revokeDeviceShare,
  revokeGuestInvite,
  sendDeviceWol,
  updateDevice,
} from '../api';
import { StringKey } from '../i18n';
import { ConfirmDialog } from './ConfirmDialog';

function formatShortDate(unixMs: number | null | undefined): string {
  if (!unixMs) return '—';
  try {
    return new Date(unixMs).toLocaleString(undefined, {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return String(unixMs);
  }
}

interface ModalShellProps {
  title: string;
  subtitle?: string;
  onClose: () => void;
  closeLabel: string;
  children: React.ReactNode;
}

const ModalShell: React.FC<ModalShellProps> = ({
  title,
  subtitle,
  onClose,
  closeLabel,
  children,
}) => {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={title}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="modal-card">
        <div className="modal-head">
          <div className="modal-head-text">
            <h2 className="modal-title">{title}</h2>
            {subtitle && <p className="modal-subtitle">{subtitle}</p>}
          </div>
          <button
            type="button"
            className="icon-ghost-btn"
            aria-label={closeLabel}
            title={closeLabel}
            onClick={onClose}
          >
            <svg
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M18 6 6 18M6 6l12 12" />
            </svg>
          </button>
        </div>
        <div className="modal-body">{children}</div>
      </div>
    </div>
  );
};

/* =====================================================================
   DEVICE SETTINGS MODAL
   ===================================================================== */
interface DeviceSettingsModalProps {
  t: (key: StringKey) => string;
  token: string;
  device: DeviceRecord;
  onClose: () => void;
  onSaved: (updated: DeviceRecord) => void;
}

export const DeviceSettingsModal: React.FC<DeviceSettingsModalProps> = ({
  t,
  token,
  device,
  onClose,
  onSaved,
}) => {
  const [name, setName] = useState(device.name || '');
  const [groupName, setGroupName] = useState(device.group_name || '');
  const [tagsText, setTagsText] = useState((device.tags || []).join(', '));
  const [macAddress, setMacAddress] = useState(device.mac_address || '');
  const [requireApproval, setRequireApproval] = useState(Boolean(device.require_approval));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError('');
    try {
      const tags = tagsText
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
      const updated = await updateDevice(token, device.device_id, {
        name: name.trim() || device.name,
        group_name: groupName.trim(),
        tags,
        mac_address: macAddress.trim(),
        require_approval: requireApproval,
      });
      onSaved(updated);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <ModalShell
      title={t('deviceSettingsTitle')}
      subtitle={device.name}
      onClose={onClose}
      closeLabel={t('close')}
    >
      <form className="flat-form" onSubmit={(e) => void handleSave(e)}>
        <div className="field">
          <label className="field-label" htmlFor="dev-set-name">
            {t('deviceNameLabel')}
          </label>
          <input
            id="dev-set-name"
            className="text-input"
            type="text"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </div>

        <div className="field">
          <label className="field-label" htmlFor="dev-set-group">
            {t('groupNameLabel')}
          </label>
          <input
            id="dev-set-group"
            className="text-input"
            type="text"
            placeholder={t('groupNamePlaceholder')}
            value={groupName}
            onChange={(e) => setGroupName(e.target.value)}
          />
        </div>

        <div className="field">
          <label className="field-label" htmlFor="dev-set-tags">
            {t('tagsLabel')}
          </label>
          <input
            id="dev-set-tags"
            className="text-input"
            type="text"
            placeholder={t('tagsPlaceholder')}
            value={tagsText}
            onChange={(e) => setTagsText(e.target.value)}
          />
        </div>

        <div className="field">
          <label className="field-label" htmlFor="dev-set-mac">
            {t('macAddressLabel')}
          </label>
          <input
            id="dev-set-mac"
            className="text-input mono"
            type="text"
            autoCapitalize="none"
            autoCorrect="off"
            placeholder={t('macAddressPlaceholder')}
            value={macAddress}
            onChange={(e) => setMacAddress(e.target.value)}
          />
        </div>

        <label className="check-row">
          <input
            type="checkbox"
            checked={requireApproval}
            onChange={(e) => setRequireApproval(e.target.checked)}
          />
          <span>{t('requireApprovalLabel')}</span>
        </label>

        {error && <div className="notice error">{error}</div>}

        <div className="modal-actions">
          <button type="button" className="btn btn-secondary" onClick={onClose} disabled={busy}>
            {t('cancel')}
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {busy ? t('saving') : t('save')}
          </button>
        </div>
      </form>
    </ModalShell>
  );
};

/* =====================================================================
   GUEST INVITE LINKS MODAL
   ===================================================================== */
interface GuestInvitesModalProps {
  t: (key: StringKey) => string;
  token: string;
  device: DeviceRecord;
  onClose: () => void;
}

export const GuestInvitesModal: React.FC<GuestInvitesModalProps> = ({
  t,
  token,
  device,
  onClose,
}) => {
  const [invites, setInvites] = useState<GuestInviteRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const [permission, setPermission] = useState<'view_only' | 'control'>('view_only');
  const [expiresInSecs, setExpiresInSecs] = useState<number>(3600);
  const [maxUses, setMaxUses] = useState<number>(1);
  const [label, setLabel] = useState('');
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [createdInvite, setCreatedInvite] = useState<GuestInviteRecord | null>(null);
  const [pendingRevokeInvite, setPendingRevokeInvite] = useState<GuestInviteRecord | null>(null);

  const load = async () => {
    setLoading(true);
    setError('');
    try {
      const list = await listGuestInvites(token, device.device_id);
      setInvites(list);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [device.device_id]);

  const buildGuestUrl = (code: string) => {
    if (typeof window === 'undefined') return `/?guest=${encodeURIComponent(code)}`;
    return `${window.location.origin}/?guest=${encodeURIComponent(code)}`;
  };

  const handleCopy = (id: string, code: string) => {
    navigator.clipboard
      ?.writeText(buildGuestUrl(code))
      .then(() => {
        setCopiedId(id);
        window.setTimeout(() => setCopiedId((prev) => (prev === id ? null : prev)), 1600);
      })
      .catch(() => {});
  };

  const handleCreate = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError('');
    try {
      const inv = await createGuestInvite(token, device.device_id, {
        label: label.trim() || null,
        permission,
        max_uses: maxUses,
        expires_in_secs: expiresInSecs,
      });
      setCreatedInvite(inv);
      setLabel('');
      setInvites((prev) => [inv, ...prev]);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRevoke = async (inviteId: string) => {
    setError('');
    try {
      await revokeGuestInvite(token, device.device_id, inviteId);
      setInvites((prev) =>
        prev.map((inv) =>
          inv.id === inviteId ? { ...inv, revoked_at_unix_ms: Date.now() } : inv
        )
      );
      if (createdInvite?.id === inviteId) setCreatedInvite(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const now = Date.now();

  return (
    <ModalShell
      title={t('guestLinksTitle')}
      subtitle={`${device.name} · ${t('guestLinksHint')}`}
      onClose={onClose}
      closeLabel={t('close')}
    >
      <form className="flat-form" onSubmit={(e) => void handleCreate(e)}>
        <div className="quality-row">
          <span className="quality-row-label">{t('permissionLabel')}</span>
          <div className="segmented">
            <button
              type="button"
              className={`seg-btn ${permission === 'view_only' ? 'active' : ''}`}
              onClick={() => setPermission('view_only')}
            >
              {t('viewOnly')}
            </button>
            <button
              type="button"
              className={`seg-btn ${permission === 'control' ? 'active' : ''}`}
              onClick={() => setPermission('control')}
            >
              {t('fullControl')}
            </button>
          </div>
        </div>

        <div className="quality-row">
          <span className="quality-row-label">{t('expiresInLabel')}</span>
          <div className="segmented">
            {[
              { secs: 3600, label: t('expiry1h') },
              { secs: 86400, label: t('expiry24h') },
              { secs: 604800, label: t('expiry7d') },
            ].map((opt) => (
              <button
                key={opt.secs}
                type="button"
                className={`seg-btn ${expiresInSecs === opt.secs ? 'active' : ''}`}
                onClick={() => setExpiresInSecs(opt.secs)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>

        <div className="quality-row">
          <span className="quality-row-label">{t('maxUsesLabel')}</span>
          <div className="segmented">
            {[
              { val: 1, label: '1' },
              { val: 5, label: '5' },
              { val: 0, label: t('usesUnlimited') },
            ].map((opt) => (
              <button
                key={opt.val}
                type="button"
                className={`seg-btn ${maxUses === opt.val ? 'active' : ''}`}
                onClick={() => setMaxUses(opt.val)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>

        <div className="field">
          <label className="field-label" htmlFor="guest-label">
            {t('guestLabel')}
          </label>
          <div className="input-row">
            <input
              id="guest-label"
              className="text-input"
              type="text"
              placeholder={t('guestLabelPlaceholder')}
              value={label}
              onChange={(e) => setLabel(e.target.value)}
            />
            <button type="submit" className="btn btn-primary" disabled={busy}>
              {t('create')}
            </button>
          </div>
        </div>

        {createdInvite && (
          <div className="highlight-copy-box">
            <div className="highlight-copy-url mono">{buildGuestUrl(createdInvite.code)}</div>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => handleCopy(createdInvite.id, createdInvite.code)}
            >
              {copiedId === createdInvite.id ? t('linkCopied') : t('copyLink')}
            </button>
          </div>
        )}

        {error && <div className="notice error">{error}</div>}
      </form>

      <div className="modal-section">
        <div className="section-mini-head">{t('activeLinks')}</div>
        {loading ? (
          <div className="field-hint">…</div>
        ) : invites.length === 0 ? (
          <div className="field-hint">{t('noGuestLinksYet')}</div>
        ) : (
          <div className="compact-list">
            {invites.map((inv) => {
              const revoked = Boolean(inv.revoked_at_unix_ms);
              const expired = !revoked && inv.expires_at_unix_ms <= now;
              const inactive = revoked || expired;
              const usesStr =
                inv.max_uses === 0
                  ? `${inv.uses_count} / ∞`
                  : `${inv.uses_count} / ${inv.max_uses}`;
              return (
                <div key={inv.id} className={`compact-row ${inactive ? 'muted-row' : ''}`}>
                  <div className="compact-row-main">
                    <div className="compact-row-title-line">
                      <span className="compact-row-title">
                        {inv.label || <span className="mono">{inv.code}</span>}
                      </span>
                      <span className="meta-chip">
                        {inv.permission === 'control' ? t('fullControl') : t('viewOnly')}
                      </span>
                      {revoked && <span className="meta-chip danger">{t('statusRevoked')}</span>}
                      {expired && <span className="meta-chip">{t('statusExpired')}</span>}
                    </div>
                    <div className="compact-row-sub">
                      {t('usesLabel')}: {usesStr} · {t('expiresLabel')}:{' '}
                      {formatShortDate(inv.expires_at_unix_ms)}
                    </div>
                  </div>
                  {!inactive && (
                    <div className="compact-row-actions">
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        onClick={() => handleCopy(inv.id, inv.code)}
                      >
                        {copiedId === inv.id ? t('copied') : t('copyLink')}
                      </button>
                      <button
                        type="button"
                        className="btn-text-danger btn-sm"
                        onClick={() => setPendingRevokeInvite(inv)}
                      >
                        {t('revoke')}
                      </button>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {pendingRevokeInvite && (
        <ConfirmDialog
          title={t('confirmRevokeInviteTitle')}
          description={`${pendingRevokeInvite.label || pendingRevokeInvite.code} — ${t('confirmRevokeInviteDesc')}`}
          confirmLabel={t('revoke')}
          cancelLabel={t('cancel')}
          onCancel={() => setPendingRevokeInvite(null)}
          onConfirm={() => {
            const targetId = pendingRevokeInvite.id;
            setPendingRevokeInvite(null);
            void handleRevoke(targetId);
          }}
        />
      )}
    </ModalShell>
  );
};

/* =====================================================================
   MULTI-USER DEVICE SHARES MODAL
   ===================================================================== */
interface DeviceSharesModalProps {
  t: (key: StringKey) => string;
  token: string;
  device: DeviceRecord;
  onClose: () => void;
}

export const DeviceSharesModal: React.FC<DeviceSharesModalProps> = ({
  t,
  token,
  device,
  onClose,
}) => {
  const [shares, setShares] = useState<DeviceShareRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  const [username, setUsername] = useState('');
  const [permission, setPermission] = useState<'view_only' | 'control'>('view_only');
  const [allowFileTransfer, setAllowFileTransfer] = useState(false);
  const [requireApproval, setRequireApproval] = useState(false);
  const [expiresInSecs, setExpiresInSecs] = useState<number | null>(null);
  const [pendingRevokeShare, setPendingRevokeShare] = useState<DeviceShareRecord | null>(null);

  const load = async () => {
    setLoading(true);
    setError('');
    try {
      const list = await listDeviceShares(token, device.device_id);
      setShares(list);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [device.device_id]);

  const handleShare = async (e: React.FormEvent) => {
    e.preventDefault();
    const target = username.trim();
    if (!target) {
      setError(t('errEnterUsername'));
      return;
    }
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const created = await createDeviceShare(token, device.device_id, {
        username: target,
        permission,
        allow_file_transfer: allowFileTransfer,
        require_approval: requireApproval,
        expires_in_secs: expiresInSecs,
      });
      setShares((prev) => [
        created,
        ...prev.filter((s) => s.grantee_user_id !== created.grantee_user_id),
      ]);
      setUsername('');
      setNotice(t('shareCreatedOk'));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRevoke = async (granteeUserId: string) => {
    setError('');
    try {
      await revokeDeviceShare(token, device.device_id, granteeUserId);
      setShares((prev) => prev.filter((s) => s.grantee_user_id !== granteeUserId));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <ModalShell
      title={t('shareAccessTitle')}
      subtitle={`${device.name} · ${t('shareAccessHint')}`}
      onClose={onClose}
      closeLabel={t('close')}
    >
      <form className="flat-form" onSubmit={(e) => void handleShare(e)}>
        <div className="field">
          <label className="field-label" htmlFor="share-target-user">
            {t('targetUsernameLabel')}
          </label>
          <input
            id="share-target-user"
            className="text-input"
            type="text"
            autoCapitalize="none"
            autoCorrect="off"
            placeholder={t('targetUsernamePlaceholder')}
            value={username}
            onChange={(e) => setUsername(e.target.value)}
          />
        </div>

        <div className="quality-row">
          <span className="quality-row-label">{t('permissionLabel')}</span>
          <div className="segmented">
            <button
              type="button"
              className={`seg-btn ${permission === 'view_only' ? 'active' : ''}`}
              onClick={() => setPermission('view_only')}
            >
              {t('viewOnly')}
            </button>
            <button
              type="button"
              className={`seg-btn ${permission === 'control' ? 'active' : ''}`}
              onClick={() => setPermission('control')}
            >
              {t('fullControl')}
            </button>
          </div>
        </div>

        <div className="quality-row">
          <span className="quality-row-label">{t('expiresInLabel')}</span>
          <div className="segmented">
            {[
              { secs: null as number | null, label: t('expiryNever') },
              { secs: 86400, label: t('expiry24h') },
              { secs: 604800, label: t('expiry7d') },
              { secs: 2592000, label: t('expiry30d') },
            ].map((opt) => (
              <button
                key={String(opt.secs)}
                type="button"
                className={`seg-btn ${expiresInSecs === opt.secs ? 'active' : ''}`}
                onClick={() => setExpiresInSecs(opt.secs)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>

        <label className="check-row">
          <input
            type="checkbox"
            checked={allowFileTransfer}
            onChange={(e) => setAllowFileTransfer(e.target.checked)}
          />
          <span>{t('allowFileTransferLabel')}</span>
        </label>

        <label className="check-row">
          <input
            type="checkbox"
            checked={requireApproval}
            onChange={(e) => setRequireApproval(e.target.checked)}
          />
          <span>{t('requireApprovalLabel')}</span>
        </label>

        {notice && <div className="notice">{notice}</div>}
        {error && <div className="notice error">{error}</div>}

        <div className="actions-start">
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {t('actionShareAccess')}
          </button>
        </div>
      </form>

      <div className="modal-section">
        <div className="section-mini-head">{t('currentShares')}</div>
        {loading ? (
          <div className="field-hint">…</div>
        ) : shares.length === 0 ? (
          <div className="field-hint">{t('noSharesYet')}</div>
        ) : (
          <div className="compact-list">
            {shares.map((s) => (
              <div key={s.grantee_user_id} className="compact-row">
                <div className="compact-row-main">
                  <div className="compact-row-title-line">
                    <span className="compact-row-title">
                      {s.grantee_display_name || `@${s.grantee_username}`}
                    </span>
                    <span className="meta-chip">
                      {s.permission === 'control' ? t('fullControl') : t('viewOnly')}
                    </span>
                    {s.allow_file_transfer && (
                      <span className="meta-chip">{t('allowFileTransferLabel')}</span>
                    )}
                  </div>
                  <div className="compact-row-sub">
                    <span className="mono">@{s.grantee_username}</span>
                    {s.expires_at_unix_ms
                      ? ` · ${t('expiresLabel')}: ${formatShortDate(s.expires_at_unix_ms)}`
                      : ` · ${t('expiryNever')}`}
                  </div>
                </div>
                <button
                  type="button"
                  className="btn-text-danger btn-sm"
                  onClick={() => setPendingRevokeShare(s)}
                >
                  {t('revoke')}
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      {pendingRevokeShare && (
        <ConfirmDialog
          title={t('confirmRevokeShareTitle')}
          description={`@${pendingRevokeShare.grantee_username} — ${t('confirmRevokeShareDesc')}`}
          confirmLabel={t('revoke')}
          cancelLabel={t('cancel')}
          onCancel={() => setPendingRevokeShare(null)}
          onConfirm={() => {
            const targetId = pendingRevokeShare.grantee_user_id;
            setPendingRevokeShare(null);
            void handleRevoke(targetId);
          }}
        />
      )}
    </ModalShell>
  );
};

/* =====================================================================
   WAKE-ON-LAN MODAL
   ===================================================================== */
interface WolModalProps {
  t: (key: StringKey) => string;
  token: string;
  device: DeviceRecord;
  allDevices: DeviceRecord[];
  onClose: () => void;
  onSent: (msg: string) => void;
}

export const WolModal: React.FC<WolModalProps> = ({
  t,
  token,
  device,
  allDevices,
  onClose,
  onSent,
}) => {
  const [macAddress, setMacAddress] = useState(device.mac_address || '');
  const [broadcastAddr, setBroadcastAddr] = useState('');
  const [relayDeviceId, setRelayDeviceId] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const relayCandidates = allDevices.filter(
    (d) =>
      d.device_id !== device.device_id &&
      isOwnedDevice(d) &&
      d.online &&
      Boolean(d.control_connected)
  );

  const handleSend = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError('');
    try {
      const res = await sendDeviceWol(token, device.device_id, {
        mac_address: macAddress.trim() || undefined,
        broadcast_addr: broadcastAddr.trim() || undefined,
        relay_via_device_id: relayDeviceId || undefined,
      });
      onSent(`${t('wolSentOk')} (${res.mac_address} · ${res.via})`);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <ModalShell
      title={t('wolTitle')}
      subtitle={device.name}
      onClose={onClose}
      closeLabel={t('close')}
    >
      <form className="flat-form" onSubmit={(e) => void handleSend(e)}>
        <div className="field">
          <label className="field-label" htmlFor="wol-mac">
            {t('macAddressLabel')}
          </label>
          <input
            id="wol-mac"
            className="text-input mono"
            type="text"
            autoCapitalize="none"
            autoCorrect="off"
            placeholder={t('macAddressPlaceholder')}
            value={macAddress}
            onChange={(e) => setMacAddress(e.target.value)}
          />
        </div>

        <div className="field">
          <label className="field-label" htmlFor="wol-relay-via">
            {t('wolRelayViaLabel')}
          </label>
          <select
            id="wol-relay-via"
            className="select-input"
            value={relayDeviceId}
            onChange={(e) => setRelayDeviceId(e.target.value)}
          >
            <option value="">{t('wolDirectFromServer')}</option>
            {relayCandidates.map((cand) => (
              <option key={cand.device_id} value={cand.device_id}>
                {cand.name}
              </option>
            ))}
          </select>
        </div>

        <div className="field">
          <label className="field-label" htmlFor="wol-broadcast">
            {t('wolBroadcastLabel')}
          </label>
          <input
            id="wol-broadcast"
            className="text-input mono"
            type="text"
            placeholder={t('wolBroadcastPlaceholder')}
            value={broadcastAddr}
            onChange={(e) => setBroadcastAddr(e.target.value)}
          />
        </div>

        {error && <div className="notice error">{error}</div>}

        <div className="modal-actions">
          <button type="button" className="btn btn-secondary" onClick={onClose} disabled={busy}>
            {t('cancel')}
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {t('wolSendBtn')}
          </button>
        </div>
      </form>
    </ModalShell>
  );
};
