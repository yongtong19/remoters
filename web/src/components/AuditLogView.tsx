import React, { useEffect, useMemo, useState } from 'react';
import { AuditLogRecord, DeviceRecord, listAuditLogs } from '../api';
import { StringKey } from '../i18n';

interface AuditLogViewProps {
  t: (key: StringKey) => string;
  token: string;
  devices: DeviceRecord[];
}

type AuditCategory = 'all' | 'sessions' | 'guests' | 'commands' | 'wol' | 'auth';

function categorizeEvent(eventType: string): Exclude<AuditCategory, 'all'> {
  const lower = (eventType || '').toLowerCase();
  if (lower.includes('wol') || lower.includes('wake')) return 'wol';
  if (lower.includes('guest')) return 'guests';
  if (lower.includes('command') || lower.includes('share_') || lower.includes('privacy') || lower.includes('rotate')) {
    return 'commands';
  }
  if (
    lower.includes('login') ||
    lower.includes('register') ||
    lower.includes('logout') ||
    lower.includes('password') ||
    lower.includes('totp') ||
    lower.includes('2fa') ||
    lower.includes('session_revoke') ||
    lower.includes('invite')
  ) {
    return 'auth';
  }
  return 'sessions';
}

function formatAuditTime(unixMs: number): string {
  try {
    return new Date(unixMs).toLocaleString(undefined, {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch {
    return String(unixMs);
  }
}

function formatDetails(details: Record<string, unknown> | null | undefined): string {
  if (!details || typeof details !== 'object') return '';
  const pairs = Object.entries(details)
    .filter(([, v]) => v !== null && v !== undefined && v !== '')
    .slice(0, 4)
    .map(([k, v]) => `${k}=${typeof v === 'object' ? JSON.stringify(v) : String(v)}`);
  return pairs.join(' · ');
}

export const AuditLogView: React.FC<AuditLogViewProps> = ({ t, token, devices }) => {
  const [logs, setLogs] = useState<AuditLogRecord[]>([]);
  const [deviceFilter, setDeviceFilter] = useState<string>('');
  const [category, setCategory] = useState<AuditCategory>('all');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');

  const deviceNames = useMemo(() => {
    const map = new Map<string, string>();
    for (const d of devices) {
      map.set(d.device_id, d.name);
    }
    return map;
  }, [devices]);

  const load = async () => {
    setLoading(true);
    setError('');
    try {
      const items = await listAuditLogs(token, {
        deviceId: deviceFilter || undefined,
        limit: 120,
      });
      setLogs(items);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [token, deviceFilter]);

  const filtered = useMemo(() => {
    if (category === 'all') return logs;
    return logs.filter((item) => categorizeEvent(item.event_type) === category);
  }, [logs, category]);

  const categories: { id: AuditCategory; label: string }[] = [
    { id: 'all', label: t('auditCatAll') },
    { id: 'sessions', label: t('auditCatSessions') },
    { id: 'guests', label: t('auditCatGuests') },
    { id: 'commands', label: t('auditCatCommands') },
    { id: 'wol', label: t('auditCatWol') },
    { id: 'auth', label: t('auditCatAuth') },
  ];

  return (
    <div className="calm-stage">
      <div className="calm-block wide">
        <div className="calm-head">
          <div className="calm-head-row">
            <h1 className="calm-title">{t('auditTitle')}</h1>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => void load()}
              disabled={loading}
            >
              {t('refresh')}
            </button>
          </div>
          <p className="calm-subtitle">{t('auditSubtitle')}</p>
        </div>

        <div className="audit-toolbar">
          <div className="segmented">
            {categories.map((cat) => (
              <button
                key={cat.id}
                type="button"
                className={`seg-btn ${category === cat.id ? 'active' : ''}`}
                onClick={() => setCategory(cat.id)}
              >
                {cat.label}
              </button>
            ))}
          </div>

          <select
            className="select-input audit-device-select"
            value={deviceFilter}
            onChange={(e) => setDeviceFilter(e.target.value)}
            aria-label={t('auditAllDevices')}
          >
            <option value="">{t('auditAllDevices')}</option>
            {devices.map((d) => (
              <option key={d.device_id} value={d.device_id}>
                {d.name}
              </option>
            ))}
          </select>
        </div>

        {error && <div className="notice error">{error}</div>}

        {loading ? (
          <div className="flat-empty">
            <div className="field-hint">…</div>
          </div>
        ) : filtered.length === 0 ? (
          <div className="flat-empty">
            <div className="flat-empty-title">{t('auditEmpty')}</div>
          </div>
        ) : (
          <div className="audit-list">
            {filtered.map((entry) => {
              const devLabel = entry.device_id
                ? deviceNames.get(entry.device_id) || entry.device_id
                : null;
              const detailStr = formatDetails(entry.details);
              return (
                <div key={entry.id} className="audit-row">
                  <div className="audit-row-top">
                    <div className="audit-row-left">
                      <span className="meta-chip mono">{entry.event_type}</span>
                      {entry.actor_username && (
                        <span className="audit-actor mono">@{entry.actor_username}</span>
                      )}
                      {devLabel && <span className="audit-device">{devLabel}</span>}
                    </div>
                    <span className="audit-time mono">{formatAuditTime(entry.created_at_unix_ms)}</span>
                  </div>
                  {(entry.source_ip || entry.protocol || entry.duration_ms != null || detailStr) && (
                    <div className="audit-row-meta mono">
                      {[
                        entry.source_ip,
                        entry.protocol,
                        entry.duration_ms != null ? `${entry.duration_ms}ms` : null,
                        detailStr || null,
                      ]
                        .filter(Boolean)
                        .join(' · ')}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
};
