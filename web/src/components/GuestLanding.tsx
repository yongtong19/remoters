import React, { useEffect, useState } from 'react';
import {
  GuestInvitePublicInfo,
  GuestRedeemResponse,
  formatPlatformName,
  getGuestInvitePublic,
  redeemGuestInvite,
  requestHostApproval,
} from '../api';
import { StringKey } from '../i18n';
import { CodecChoice, ResolutionPreset } from '../webrtc/protocol';
import { ConnectFormState, formatResolutionLabel } from './HomeWorkspace';

interface GuestLandingProps {
  t: (key: StringKey) => string;
  guestCode: string;
  connectForm: ConnectFormState;
  onUpdateConnectForm: (patch: Partial<ConnectFormState>) => void;
  onStartGuestSession: (redeem: GuestRedeemResponse) => void;
  onExitGuestMode: () => void;
}

export const GuestLanding: React.FC<GuestLandingProps> = ({
  t,
  guestCode,
  connectForm,
  onUpdateConnectForm,
  onStartGuestSession,
  onExitGuestMode,
}) => {
  const [info, setInfo] = useState<GuestInvitePublicInfo | null>(null);
  const [loading, setLoading] = useState(true);
  const [connecting, setConnecting] = useState(false);
  const [waitingApproval, setWaitingApproval] = useState(false);
  const [error, setError] = useState('');
  const [advancedOpen, setAdvancedOpen] = useState(false);

  const loadInfo = async () => {
    setLoading(true);
    setError('');
    try {
      const data = await getGuestInvitePublic(guestCode);
      setInfo(data);
    } catch (err) {
      setInfo(null);
      setError(err instanceof Error ? err.message : t('guestLandingInvalid'));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void loadInfo();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [guestCode]);

  const handleConnect = async () => {
    setConnecting(true);
    setWaitingApproval(false);
    setError('');
    try {
      const redeemed = await redeemGuestInvite(guestCode);
      if (redeemed.require_approval) {
        setWaitingApproval(true);
        const approval = await requestHostApproval(redeemed.device_id, {
          guestToken: redeemed.guest_token,
          viewerLabel: info?.label ? `Guest (${info.label})` : 'Guest browser',
        });
        setWaitingApproval(false);
        if (!approval.approved) {
          setError(approval.reason || t('hostApprovalDenied'));
          setConnecting(false);
          return;
        }
      }
      onStartGuestSession(redeemed);
    } catch (err) {
      setWaitingApproval(false);
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setConnecting(false);
    }
  };

  const resOptions: ResolutionPreset[] = ['native', 'auto', '1080p', '1440p', '4k'];
  const codecOptions: { value: CodecChoice; label: string }[] = [
    { value: 'auto', label: t('optAuto') },
    { value: 'h264', label: 'H.264' },
    { value: 'hevc', label: 'HEVC' },
  ];

  const statusCls = !info
    ? 'offline'
    : !info.online
      ? 'offline'
      : info.sharing
        ? 'sharing'
        : 'online';
  const statusLabel = !info
    ? t('statusOffline')
    : !info.online
      ? t('statusOffline')
      : info.sharing
        ? t('statusSharing')
        : t('statusOnline');

  const canConnect = Boolean(info && info.online && info.sharing && !connecting);

  return (
    <main className="main-column">
      <div className="main-scroll">
        <div className="calm-stage">
          <div className="calm-block">
            <div className="guest-top-badge-row">
              <span className="meta-chip strong">{t('guestLandingBadge')}</span>
              {info && (
                <span className="meta-chip">
                  {info.permission === 'control' ? t('fullControl') : t('viewOnly')}
                </span>
              )}
              {info?.require_approval && (
                <span className="meta-chip">{t('badgeApprovalRequired')}</span>
              )}
            </div>

            {loading ? (
              <div className="calm-head">
                <h1 className="calm-title">{t('statusConnecting')}…</h1>
              </div>
            ) : !info ? (
              <>
                <div className="calm-head">
                  <h1 className="calm-title">{t('guestLandingBadge')}</h1>
                </div>
                <div className="notice error">{error || t('guestLandingInvalid')}</div>
                <div className="actions-start">
                  <button type="button" className="btn btn-secondary" onClick={onExitGuestMode}>
                    {t('guestOpenConsole')}
                  </button>
                </div>
              </>
            ) : (
              <>
                <div className="detail-header">
                  <div className="detail-title-row">
                    <h1 className="detail-title">{info.device_name}</h1>
                    <span className={`detail-status ${statusCls}`}>• {statusLabel}</span>
                  </div>
                  <div className="detail-meta-static">
                    {formatPlatformName(info.platform)}
                    {info.label ? ` · ${info.label}` : ''}
                    {info.uses_remaining != null
                      ? ` · ${info.uses_remaining} ${t('guestUsesRemaining')}`
                      : ''}
                  </div>
                </div>

                {!info.online && <div className="notice muted">{t('errDeviceOffline')}</div>}
                {info.online && !info.sharing && (
                  <div className="notice muted">{t('errDeviceNotSharing')}</div>
                )}
                {waitingApproval && <div className="notice">{t('waitingHostApproval')}</div>}
                {error && <div className="notice error">{error}</div>}

                <div className="detail-actions">
                  <button
                    type="button"
                    className="btn btn-primary"
                    disabled={!canConnect}
                    onClick={() => void handleConnect()}
                  >
                    {connecting ? t('guestLandingConnecting') : t('connectBtn')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void loadInfo()}
                    disabled={connecting}
                  >
                    {t('refresh')}
                  </button>
                </div>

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
                        <label className="field-label" htmlFor="guest-resolution">
                          {t('displayResolution')}
                        </label>
                        <select
                          id="guest-resolution"
                          className="select-input"
                          value={connectForm.resolutionPreset}
                          onChange={(e) =>
                            onUpdateConnectForm({
                              resolutionPreset: e.target.value as ResolutionPreset,
                            })
                          }
                        >
                          {resOptions.map((opt) => (
                            <option key={opt} value={opt}>
                              {formatResolutionLabel(opt, t)}
                            </option>
                          ))}
                        </select>
                      </div>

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
                    </div>
                  )}
                </div>

                <div className="guest-footer-link">
                  <button type="button" className="quiet-text-btn" onClick={onExitGuestMode}>
                    {t('guestOpenConsole')} →
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      </div>
    </main>
  );
};
