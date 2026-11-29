import React, { useEffect, useState } from 'react';
import {
  AccountUser,
  RegistrationInviteRecord,
  TotpSetupResponse,
  UserSessionRecord,
  changePassword,
  createRegistrationInvite,
  disableTotp,
  enableTotp,
  listRegistrationInvites,
  listSessions,
  revokeRegistrationInvite,
  revokeSession,
  setupTotp,
} from '../api';
import { StringKey } from '../i18n';
import { ConfirmDialog } from './ConfirmDialog';

interface AccountSecurityViewProps {
  t: (key: StringKey) => string;
  token: string;
  user: AccountUser;
  registrationMode: string;
  onRefreshUser: () => Promise<void>;
  onSignOut: () => void;
}

type SecurityTab = 'sessions' | '2fa' | 'password' | 'invites';

function formatShortTime(unixMs: number | null | undefined): string {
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

export const AccountSecurityView: React.FC<AccountSecurityViewProps> = ({
  t,
  token,
  user,
  registrationMode,
  onRefreshUser,
  onSignOut,
}) => {
  const isAdmin = user.role === 'admin';
  const [tab, setTab] = useState<SecurityTab>('sessions');

  // Sessions state
  const [sessions, setSessions] = useState<UserSessionRecord[]>([]);
  const [sessionsLoading, setSessionsLoading] = useState(false);
  const [sessionsError, setSessionsError] = useState('');

  // Change password state
  const [curPw, setCurPw] = useState('');
  const [newPw, setNewPw] = useState('');
  const [confirmPw, setConfirmPw] = useState('');
  const [pwBusy, setPwBusy] = useState(false);
  const [pwError, setPwError] = useState('');
  const [pwNotice, setPwNotice] = useState('');

  // 2FA TOTP state
  const [totpSetup, setTotpSetup] = useState<TotpSetupResponse | null>(null);
  const [totpVerifyCode, setTotpVerifyCode] = useState('');
  const [totpDisablePw, setTotpDisablePw] = useState('');
  const [totpDisableCode, setTotpDisableCode] = useState('');
  const [totpBusy, setTotpBusy] = useState(false);
  const [totpError, setTotpError] = useState('');
  const [totpNotice, setTotpNotice] = useState('');
  const [copiedField, setCopiedField] = useState<string | null>(null);

  // Admin registration invites state
  const [regInvites, setRegInvites] = useState<RegistrationInviteRecord[]>([]);
  const [regLoading, setRegLoading] = useState(false);
  const [regBusy, setRegBusy] = useState(false);
  const [regError, setRegError] = useState('');
  const [regMaxUses, setRegMaxUses] = useState<number>(1);
  const [regExpiresSecs, setRegExpiresSecs] = useState<number | null>(604800);

  // Destructive action confirmations
  const [pendingRevokeSession, setPendingRevokeSession] = useState<UserSessionRecord | null>(null);
  const [pendingRevokeInvite, setPendingRevokeInvite] = useState<RegistrationInviteRecord | null>(
    null
  );

  const loadSessions = async () => {
    setSessionsLoading(true);
    setSessionsError('');
    try {
      const list = await listSessions(token);
      setSessions(list);
    } catch (err) {
      setSessionsError(err instanceof Error ? err.message : String(err));
    } finally {
      setSessionsLoading(false);
    }
  };

  const loadRegInvites = async () => {
    if (!isAdmin) return;
    setRegLoading(true);
    setRegError('');
    try {
      const list = await listRegistrationInvites(token);
      setRegInvites(list);
    } catch (err) {
      setRegError(err instanceof Error ? err.message : String(err));
    } finally {
      setRegLoading(false);
    }
  };

  useEffect(() => {
    if (tab === 'sessions') {
      void loadSessions();
    } else if (tab === 'invites' && isAdmin) {
      void loadRegInvites();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, token, isAdmin]);

  const copyText = (key: string, val: string) => {
    navigator.clipboard
      ?.writeText(val)
      .then(() => {
        setCopiedField(key);
        window.setTimeout(() => setCopiedField((p) => (p === key ? null : p)), 1500);
      })
      .catch(() => {});
  };

  const handleRevokeSession = async (sessionId: string, isCurrent: boolean) => {
    setSessionsError('');
    try {
      await revokeSession(token, sessionId);
      if (isCurrent) {
        onSignOut();
      } else {
        setSessions((prev) => prev.filter((s) => s.session_id !== sessionId));
      }
    } catch (err) {
      setSessionsError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleChangePassword = async (e: React.FormEvent) => {
    e.preventDefault();
    setPwError('');
    setPwNotice('');
    if (!curPw || !newPw) {
      setPwError(t('errEnterPassword'));
      return;
    }
    if (newPw !== confirmPw) {
      setPwError(t('passwordMismatch'));
      return;
    }
    setPwBusy(true);
    try {
      await changePassword(token, curPw, newPw);
      setCurPw('');
      setNewPw('');
      setConfirmPw('');
      setPwNotice(t('passwordChangedOk'));
    } catch (err) {
      setPwError(err instanceof Error ? err.message : String(err));
    } finally {
      setPwBusy(false);
    }
  };

  const handleStartTotpSetup = async () => {
    setTotpBusy(true);
    setTotpError('');
    setTotpNotice('');
    try {
      const res = await setupTotp(token);
      setTotpSetup(res);
      setTotpVerifyCode('');
    } catch (err) {
      setTotpError(err instanceof Error ? err.message : String(err));
    } finally {
      setTotpBusy(false);
    }
  };

  const handleEnableTotp = async (e: React.FormEvent) => {
    e.preventDefault();
    setTotpBusy(true);
    setTotpError('');
    setTotpNotice('');
    try {
      await enableTotp(token, totpVerifyCode);
      setTotpSetup(null);
      setTotpVerifyCode('');
      setTotpNotice(t('totpEnabledOk'));
      await onRefreshUser();
    } catch (err) {
      setTotpError(err instanceof Error ? err.message : String(err));
    } finally {
      setTotpBusy(false);
    }
  };

  const handleDisableTotp = async (e: React.FormEvent) => {
    e.preventDefault();
    setTotpBusy(true);
    setTotpError('');
    setTotpNotice('');
    try {
      await disableTotp(token, {
        password: totpDisablePw || undefined,
        code: totpDisableCode || undefined,
      });
      setTotpDisablePw('');
      setTotpDisableCode('');
      setTotpNotice(t('totpDisabledOk'));
      await onRefreshUser();
    } catch (err) {
      setTotpError(err instanceof Error ? err.message : String(err));
    } finally {
      setTotpBusy(false);
    }
  };

  const handleCreateRegInvite = async (e: React.FormEvent) => {
    e.preventDefault();
    setRegBusy(true);
    setRegError('');
    try {
      const inv = await createRegistrationInvite(token, {
        max_uses: regMaxUses,
        expires_in_secs: regExpiresSecs,
      });
      setRegInvites((prev) => [inv, ...prev]);
    } catch (err) {
      setRegError(err instanceof Error ? err.message : String(err));
    } finally {
      setRegBusy(false);
    }
  };

  const handleRevokeRegInvite = async (inviteId: string) => {
    setRegError('');
    try {
      await revokeRegistrationInvite(token, inviteId);
      setRegInvites((prev) =>
        prev.map((inv) =>
          inv.id === inviteId ? { ...inv, revoked_at_unix_ms: Date.now() } : inv
        )
      );
    } catch (err) {
      setRegError(err instanceof Error ? err.message : String(err));
    }
  };

  const displayName = (user.display_name || '').trim();
  const hasDistinctDisplay = Boolean(displayName && displayName !== user.username);
  const regModeLabel =
    registrationMode === 'closed'
      ? t('regModeClosed')
      : registrationMode === 'invite'
        ? t('regModeInvite')
        : t('regModeOpen');

  return (
    <div className="calm-stage">
      <div className="calm-block wide">
        <div className="detail-header">
          <div className="calm-head-row">
            <div className="detail-title-row">
              <h1 className="detail-title">
                {hasDistinctDisplay ? displayName : `@${user.username}`}
              </h1>
              <span className="meta-chip strong">
                {isAdmin ? t('badgeAdmin') : t('badgeMember')}
              </span>
              {user.totp_enabled && (
                <span className="meta-chip online">{t('totpShortBadge')}</span>
              )}
            </div>
            <button type="button" className="btn-text-danger" onClick={onSignOut}>
              {t('signOut')}
            </button>
          </div>
          {hasDistinctDisplay && <div className="detail-meta-static mono">@{user.username}</div>}
        </div>

        <div className="segmented" style={{ alignSelf: 'flex-start' }}>
          <button
            type="button"
            className={`seg-btn ${tab === 'sessions' ? 'active' : ''}`}
            onClick={() => setTab('sessions')}
          >
            {t('tabSessions')}
          </button>
          <button
            type="button"
            className={`seg-btn ${tab === '2fa' ? 'active' : ''}`}
            onClick={() => setTab('2fa')}
          >
            {t('tabTwoFactor')}
          </button>
          <button
            type="button"
            className={`seg-btn ${tab === 'password' ? 'active' : ''}`}
            onClick={() => setTab('password')}
          >
            {t('tabPassword')}
          </button>
          {isAdmin && (
            <button
              type="button"
              className={`seg-btn ${tab === 'invites' ? 'active' : ''}`}
              onClick={() => setTab('invites')}
            >
              {t('tabAdminInvites')}
            </button>
          )}
        </div>

        {tab === 'sessions' && (
          <div className="security-section">
            <div className="calm-head-row">
              <h2 className="section-title">{t('activeSessionsTitle')}</h2>
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => void loadSessions()}
                disabled={sessionsLoading}
              >
                {t('refresh')}
              </button>
            </div>
            {sessionsError && <div className="notice error">{sessionsError}</div>}
            {sessionsLoading ? (
              <div className="field-hint">…</div>
            ) : sessions.length === 0 ? (
              <div className="field-hint">{t('noSessionsYet')}</div>
            ) : (
              <div className="compact-list">
                {sessions.map((s) => (
                  <div key={s.session_id} className="compact-row">
                    <div className="compact-row-main">
                      <div className="compact-row-title-line">
                        <span className="compact-row-title">
                          {s.device_label || t('clientFallbackLabel')}
                        </span>
                        {s.current && (
                          <span className="meta-chip online">{t('currentSessionBadge')}</span>
                        )}
                      </div>
                      <div className="compact-row-sub">
                        {s.ip_address ? <span className="mono">{s.ip_address}</span> : '—'} ·{' '}
                        {t('lastActiveLabel')}: {formatShortTime(s.last_used_unix_ms)}
                      </div>
                    </div>
                    <button
                      type="button"
                      className="btn-text-danger btn-sm"
                      onClick={() => setPendingRevokeSession(s)}
                    >
                      {t('revoke')}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        {tab === '2fa' && (
          <div className="security-section">
            <div className="calm-head-row">
              <h2 className="section-title">{t('totpTitle')}</h2>
              <span className={`meta-chip ${user.totp_enabled ? 'online' : ''}`}>
                {user.totp_enabled ? t('totpEnabledBadge') : t('totpDisabledBadge')}
              </span>
            </div>

            {totpNotice && <div className="notice">{totpNotice}</div>}
            {totpError && <div className="notice error">{totpError}</div>}

            {!user.totp_enabled ? (
              !totpSetup ? (
                <div className="actions-start">
                  <button
                    type="button"
                    className="btn btn-primary"
                    disabled={totpBusy}
                    onClick={() => void handleStartTotpSetup()}
                  >
                    {t('totpSetupBtn')}
                  </button>
                </div>
              ) : (
                <form className="flat-form" onSubmit={(e) => void handleEnableTotp(e)}>
                  <p className="calm-subtitle">
                    {totpSetup.qr_code_data_url ? t('totpScanQrHint') : t('totpSetupHint')}
                  </p>

                  {totpSetup.qr_code_data_url &&
                    totpSetup.qr_code_data_url.startsWith('data:image/') && (
                      <div className="totp-qr-wrap">
                        <img
                          className="totp-qr-img"
                          src={totpSetup.qr_code_data_url}
                          alt={t('totpTitle')}
                        />
                      </div>
                    )}

                  <div className="field">
                    <span className="field-label">{t('totpManualSecret')}</span>
                    <div className="highlight-copy-box">
                      <div className="highlight-copy-url mono">{totpSetup.secret}</div>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        onClick={() => copyText('secret', totpSetup.secret)}
                      >
                        {copiedField === 'secret' ? t('copied') : t('copy')}
                      </button>
                    </div>
                  </div>

                  <div className="field">
                    <span className="field-label">{t('totpUriLabel')}</span>
                    <div className="highlight-copy-box">
                      <div className="highlight-copy-url mono">{totpSetup.otpauth_uri}</div>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        onClick={() => copyText('uri', totpSetup.otpauth_uri)}
                      >
                        {copiedField === 'uri' ? t('copied') : t('copy')}
                      </button>
                    </div>
                  </div>

                  <div className="field">
                    <label className="field-label" htmlFor="totp-verify-code">
                      {t('totpCode')}
                    </label>
                    <input
                      id="totp-verify-code"
                      className="text-input mono totp-input"
                      type="text"
                      inputMode="numeric"
                      autoComplete="one-time-code"
                      maxLength={8}
                      placeholder={t('totpCodePlaceholder')}
                      value={totpVerifyCode}
                      onChange={(e) => setTotpVerifyCode(e.target.value)}
                    />
                  </div>

                  <div className="actions-start">
                    <button type="submit" className="btn btn-primary" disabled={totpBusy}>
                      {t('totpEnableBtn')}
                    </button>
                    <button
                      type="button"
                      className="btn btn-secondary"
                      onClick={() => setTotpSetup(null)}
                      disabled={totpBusy}
                    >
                      {t('cancel')}
                    </button>
                  </div>
                </form>
              )
            ) : (
              <form className="flat-form" onSubmit={(e) => void handleDisableTotp(e)}>
                <p className="calm-subtitle">{t('totpDisableHint')}</p>
                <div className="field">
                  <label className="field-label" htmlFor="totp-dis-pw">
                    {t('currentPasswordLabel')}
                  </label>
                  <input
                    id="totp-dis-pw"
                    className="text-input"
                    type="password"
                    autoComplete="current-password"
                    value={totpDisablePw}
                    onChange={(e) => setTotpDisablePw(e.target.value)}
                  />
                </div>
                <div className="field">
                  <label className="field-label" htmlFor="totp-dis-code">
                    {t('totpCode')}
                  </label>
                  <input
                    id="totp-dis-code"
                    className="text-input mono totp-input"
                    type="text"
                    inputMode="numeric"
                    maxLength={8}
                    placeholder={t('totpCodePlaceholder')}
                    value={totpDisableCode}
                    onChange={(e) => setTotpDisableCode(e.target.value)}
                  />
                </div>
                <div className="actions-start">
                  <button type="submit" className="btn-text-danger" disabled={totpBusy}>
                    {t('totpDisableBtn')}
                  </button>
                </div>
              </form>
            )}
          </div>
        )}

        {tab === 'password' && (
          <div className="security-section">
            <h2 className="section-title">{t('changePasswordTitle')}</h2>
            <form className="flat-form" onSubmit={(e) => void handleChangePassword(e)}>
              <div className="field">
                <label className="field-label" htmlFor="pw-cur">
                  {t('currentPasswordLabel')}
                </label>
                <input
                  id="pw-cur"
                  className="text-input"
                  type="password"
                  autoComplete="current-password"
                  value={curPw}
                  onChange={(e) => setCurPw(e.target.value)}
                />
              </div>
              <div className="field">
                <label className="field-label" htmlFor="pw-new">
                  {t('newPasswordLabel')}
                </label>
                <input
                  id="pw-new"
                  className="text-input"
                  type="password"
                  autoComplete="new-password"
                  value={newPw}
                  onChange={(e) => setNewPw(e.target.value)}
                />
              </div>
              <div className="field">
                <label className="field-label" htmlFor="pw-confirm">
                  {t('confirmPasswordLabel')}
                </label>
                <input
                  id="pw-confirm"
                  className="text-input"
                  type="password"
                  autoComplete="new-password"
                  value={confirmPw}
                  onChange={(e) => setConfirmPw(e.target.value)}
                />
              </div>

              {pwNotice && <div className="notice">{pwNotice}</div>}
              {pwError && <div className="notice error">{pwError}</div>}

              <div className="actions-start">
                <button type="submit" className="btn btn-primary" disabled={pwBusy}>
                  {pwBusy ? t('saving') : t('save')}
                </button>
              </div>
            </form>
          </div>
        )}

        {tab === 'invites' && isAdmin && (
          <div className="security-section">
            <div className="calm-head-row">
              <h2 className="section-title">{t('adminInvitesTitle')}</h2>
              <span className="meta-chip">
                {t('registrationModeLabel')}: {regModeLabel}
              </span>
            </div>

            <form className="flat-form" onSubmit={(e) => void handleCreateRegInvite(e)}>
              <div className="quality-row">
                <span className="quality-row-label">{t('maxUsesLabel')}</span>
                <div className="segmented">
                  {[
                    { val: 1, label: '1' },
                    { val: 5, label: '5' },
                    { val: 20, label: '20' },
                    { val: 0, label: t('usesUnlimited') },
                  ].map((opt) => (
                    <button
                      key={opt.val}
                      type="button"
                      className={`seg-btn ${regMaxUses === opt.val ? 'active' : ''}`}
                      onClick={() => setRegMaxUses(opt.val)}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="quality-row">
                <span className="quality-row-label">{t('expiresInLabel')}</span>
                <div className="segmented">
                  {[
                    { secs: 86400 as number | null, label: t('expiry24h') },
                    { secs: 604800 as number | null, label: t('expiry7d') },
                    { secs: 2592000 as number | null, label: t('expiry30d') },
                    { secs: null as number | null, label: t('expiryNever') },
                  ].map((opt) => (
                    <button
                      key={String(opt.secs)}
                      type="button"
                      className={`seg-btn ${regExpiresSecs === opt.secs ? 'active' : ''}`}
                      onClick={() => setRegExpiresSecs(opt.secs)}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="actions-start">
                <button type="submit" className="btn btn-primary" disabled={regBusy}>
                  {t('createInviteBtn')}
                </button>
              </div>
            </form>

            {regError && <div className="notice error">{regError}</div>}

            {regLoading ? (
              <div className="field-hint">…</div>
            ) : regInvites.length === 0 ? (
              <div className="field-hint">{t('noRegInvitesYet')}</div>
            ) : (
              <div className="compact-list">
                {regInvites.map((inv) => {
                  const revoked = Boolean(inv.revoked_at_unix_ms);
                  const expired =
                    !revoked && inv.expires_at_unix_ms != null && inv.expires_at_unix_ms <= Date.now();
                  const inactive = revoked || expired;
                  const usesStr =
                    inv.max_uses === 0
                      ? `${inv.uses_count} / ∞`
                      : `${inv.uses_count} / ${inv.max_uses}`;
                  return (
                    <div key={inv.id} className={`compact-row ${inactive ? 'muted-row' : ''}`}>
                      <div className="compact-row-main">
                        <div className="compact-row-title-line">
                          <span className="compact-row-title mono">{inv.code}</span>
                          {revoked && <span className="meta-chip danger">{t('statusRevoked')}</span>}
                          {expired && <span className="meta-chip">{t('statusExpired')}</span>}
                        </div>
                        <div className="compact-row-sub">
                          {t('usesLabel')}: {usesStr} · {t('expiresLabel')}:{' '}
                          {inv.expires_at_unix_ms
                            ? formatShortTime(inv.expires_at_unix_ms)
                            : t('expiryNever')}
                        </div>
                      </div>
                      {!inactive && (
                        <div className="compact-row-actions">
                          <button
                            type="button"
                            className="btn btn-secondary btn-sm"
                            onClick={() => copyText(`reg-${inv.id}`, inv.code)}
                          >
                            {copiedField === `reg-${inv.id}` ? t('copied') : t('copyCode')}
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
        )}
      </div>

      {pendingRevokeSession && (
        <ConfirmDialog
          title={t('confirmRevokeSessionTitle')}
          description={
            pendingRevokeSession.current
              ? t('confirmRevokeCurrentSessionDesc')
              : `${pendingRevokeSession.device_label || t('clientFallbackLabel')} — ${t('confirmRevokeOtherSessionDesc')}`
          }
          confirmLabel={t('revoke')}
          cancelLabel={t('cancel')}
          onCancel={() => setPendingRevokeSession(null)}
          onConfirm={() => {
            const target = pendingRevokeSession;
            setPendingRevokeSession(null);
            void handleRevokeSession(target.session_id, target.current);
          }}
        />
      )}

      {pendingRevokeInvite && (
        <ConfirmDialog
          title={t('confirmRevokeInviteTitle')}
          description={`${pendingRevokeInvite.code} — ${t('confirmRevokeInviteDesc')}`}
          confirmLabel={t('revoke')}
          cancelLabel={t('cancel')}
          onCancel={() => setPendingRevokeInvite(null)}
          onConfirm={() => {
            const targetId = pendingRevokeInvite.id;
            setPendingRevokeInvite(null);
            void handleRevokeRegInvite(targetId);
          }}
        />
      )}
    </div>
  );
};
