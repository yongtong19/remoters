import React, { useEffect, useRef, useState } from 'react';
import { LOCALES, LocaleCode, StringKey, getLocaleMeta } from '../i18n';
import { WebRtcSession } from '../webrtc/session';

interface TopBarProps {
  locale: LocaleCode;
  t: (key: StringKey) => string;
  serverMode: boolean;
  guestMode?: boolean;
  activeTab: 'home' | number;
  sessions: WebRtcSession[];
  onSelectHome: () => void;
  onSelectSession: (id: number) => void;
  onCloseSession: (id: number) => void;
  onNewConnection: () => void;
  onChangeLocale: (loc: LocaleCode) => void;
}

export const TopBar: React.FC<TopBarProps> = ({
  locale,
  t,
  serverMode: _serverMode,
  guestMode = false,
  activeTab,
  sessions,
  onSelectHome,
  onSelectSession,
  onCloseSession,
  onNewConnection,
  onChangeLocale,
}) => {
  const [langOpen, setLangOpen] = useState(false);
  const langWrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!langOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (langWrapRef.current && !langWrapRef.current.contains(e.target as Node)) {
        setLangOpen(false);
      }
    };
    document.addEventListener('click', onDocClick);
    return () => document.removeEventListener('click', onDocClick);
  }, [langOpen]);

  const locMeta = getLocaleMeta(locale);

  return (
    <header className="topbar">
      <div className={`topbar-left ${sessions.length > 0 ? 'has-sessions' : ''}`}>
        <div
          className={`topbar-brand-slot ${activeTab === 'home' && !guestMode ? 'with-sidebar' : 'compact'} ${sessions.length > 0 ? 'has-sessions' : ''}`}
        >
          <button
            type="button"
            className="brand-btn"
            onClick={onSelectHome}
            aria-label={t('appName')}
          >
            <span className="brand-title">{t('appName')}</span>
          </button>
        </div>

        <span className="topbar-divider" aria-hidden="true" />

        <button
          type="button"
          className={`tab-pill ${activeTab === 'home' ? 'active' : ''}`}
          onClick={onSelectHome}
        >
          <span>{guestMode ? t('guestLandingBadge') : t('homeTab')}</span>
        </button>

        {sessions.map((sess) => {
          const isActive = activeTab === sess.id;
          const dotCls =
            sess.status === 'live'
              ? 'live'
              : sess.status === 'closed'
                ? 'closed'
                : 'connecting';
          return (
            <div
              key={sess.id}
              className={`tab-pill session-tab-pill ${isActive ? 'active' : ''}`}
              role="tab"
              tabIndex={0}
              aria-selected={isActive}
              onClick={() => onSelectSession(sess.id)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  onSelectSession(sess.id);
                }
              }}
            >
              <span className={`tab-dot ${dotCls}`} />
              <span className="tab-label">{sess.title}</span>
              <button
                type="button"
                className="tab-close"
                title={t('closeTab')}
                aria-label={t('closeTab')}
                onClick={(e) => {
                  e.stopPropagation();
                  onCloseSession(sess.id);
                }}
              >
                ×
              </button>
            </div>
          );
        })}

        {!guestMode && (
          <button
            type="button"
            className="tab-add-btn"
            title={t('newSession')}
            aria-label={t('newSession')}
            onClick={onNewConnection}
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M12 5v14M5 12h14" />
            </svg>
          </button>
        )}
      </div>

      <div className="topbar-right">
        <div className="lang-wrap" ref={langWrapRef}>
          <button
            type="button"
            className={`lang-trigger ${langOpen ? 'open' : ''}`}
            aria-haspopup="listbox"
            aria-expanded={langOpen}
            onClick={(e) => {
              e.stopPropagation();
              setLangOpen((v) => !v);
            }}
          >
            <span>{locMeta.shortLabel}</span>
            <svg
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="m6 9 6 6 6-6" />
            </svg>
          </button>
          {langOpen && (
            <div className="lang-menu" role="listbox">
              {LOCALES.map((loc) => {
                const selected = loc.code === locale;
                return (
                  <button
                    key={loc.code}
                    type="button"
                    className={`lang-option ${selected ? 'selected' : ''}`}
                    role="option"
                    aria-selected={selected}
                    onClick={(e) => {
                      e.stopPropagation();
                      onChangeLocale(loc.code);
                      setLangOpen(false);
                    }}
                  >
                    <span>{loc.nativeName}</span>
                    {selected && (
                      <svg
                        width="13"
                        height="13"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2.2"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                      >
                        <path d="M20 6 9 17l-5-5" />
                      </svg>
                    )}
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>
    </header>
  );
};
