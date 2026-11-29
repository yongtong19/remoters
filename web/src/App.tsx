import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  AccountUser,
  ApiError,
  DeviceRecord,
  GuestRedeemResponse,
  fetchHealthInfo,
  fetchMe,
  fetchRelayInfo,
  isOwnedDevice,
  listDevices,
  login,
  logout,
  register,
  removeDevice,
  requestHostApproval,
} from './api';
import { GuestLanding } from './components/GuestLanding';
import {
  AuthFormState,
  ConnectFormState,
  HomeSection,
  HomeWorkspace,
} from './components/HomeWorkspace';
import { SessionView } from './components/SessionView';
import { TopBar } from './components/TopBar';
import {
  LocaleCode,
  StringKey,
  detectInitialLocale,
  saveLocale,
  translate,
} from './i18n';
import {
  ThemePreference,
  applyThemePreference,
  loadThemePreference,
  nextThemePreference,
  saveThemePreference,
} from './theme';
import { CodecChoice, InputMode, ResolutionPreset } from './webrtc/protocol';
import { WebRtcSession } from './webrtc/session';

const LS_TOKEN = 'remoters_auth_token';
const LS_INPUT_MODE = 'remoters_input_mode';
const LS_LAST_ADDR = 'remoters_last_address';
const LS_QUALITY = 'remoters_quality_prefs';

function loadQualityPrefs(): {
  resolutionPreset: ResolutionPreset;
  codec: CodecChoice;
  maxFps: number | null;
  bitrateMbps: number | null;
} {
  try {
    const raw = localStorage.getItem(LS_QUALITY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<{
        resolutionPreset: ResolutionPreset;
        codec: CodecChoice;
        maxFps: number | null;
        bitrateMbps: number | null;
      }>;
      return {
        resolutionPreset: parsed.resolutionPreset || 'native',
        codec: parsed.codec || 'auto',
        maxFps: parsed.maxFps ?? null,
        bitrateMbps: parsed.bitrateMbps ?? null,
      };
    }
  } catch {
    // ignore
  }
  return { resolutionPreset: 'native', codec: 'auto', maxFps: null, bitrateMbps: null };
}

function saveQualityPrefs(prefs: {
  resolutionPreset: ResolutionPreset;
  codec: CodecChoice;
  maxFps: number | null;
  bitrateMbps: number | null;
}): void {
  try {
    localStorage.setItem(LS_QUALITY, JSON.stringify(prefs));
  } catch {
    // ignore
  }
}

export const App: React.FC = () => {
  const [locale, setLocale] = useState<LocaleCode>(() => {
    const initial = detectInitialLocale();
    if (typeof document !== 'undefined') document.documentElement.lang = initial;
    return initial;
  });

  const [theme, setTheme] = useState<ThemePreference>(() => {
    const initial = loadThemePreference();
    applyThemePreference(initial);
    return initial;
  });

  const t = useCallback((key: StringKey) => translate(locale, key), [locale]);

  const [guestCode, setGuestCode] = useState<string | null>(() => {
    const params = new URLSearchParams(window.location.search);
    const code = params.get('guest');
    return code && code.trim() ? code.trim() : null;
  });

  const [serverMode, setServerMode] = useState<boolean>(true);
  const [registrationMode, setRegistrationMode] = useState<string>('open');
  const [relayEnabled, setRelayEnabled] = useState<boolean>(false);
  const [relayMode, setRelayMode] = useState<string>('disabled');
  const [relayAddr, setRelayAddr] = useState<string | null>(null);

  const [activeTab, setActiveTab] = useState<'home' | number>('home');
  const [homeSection, setHomeSection] = useState<HomeSection>('devices');
  const [selectedDeviceId, setSelectedDeviceId] = useState<string | null>(null);

  const [token, setToken] = useState<string>(() => {
    try {
      return localStorage.getItem(LS_TOKEN) || '';
    } catch {
      return '';
    }
  });
  const [authHydrating, setAuthHydrating] = useState<boolean>(() => Boolean(token && !guestCode));
  const [user, setUser] = useState<AccountUser | null>(null);
  const [devices, setDevices] = useState<DeviceRecord[]>([]);
  const [devicesError, setDevicesError] = useState<string>('');
  const [approvalNotice, setApprovalNotice] = useState<string>('');

  const [authForm, setAuthForm] = useState<AuthFormState>({
    mode: 'signin',
    username: '',
    displayName: '',
    password: '',
    totpCode: '',
    totpRequired: false,
    inviteCode: '',
    showPassword: false,
    busy: false,
    error: '',
  });

  const [connectForm, setConnectForm] = useState<ConnectFormState>(() => {
    const q = loadQualityPrefs();
    const params = new URLSearchParams(window.location.search);
    let lastAddr = '';
    try {
      lastAddr = localStorage.getItem(LS_LAST_ADDR) || '';
    } catch {
      lastAddr = '';
    }
    return {
      address: params.get('address') || lastAddr,
      code: params.get('code') || '',
      resolutionPreset: q.resolutionPreset,
      codec: q.codec,
      maxFps: q.maxFps,
      bitrateMbps: q.bitrateMbps,
      notice: '',
      noticeIsError: false,
    };
  });

  const [inputMode, setInputMode] = useState<InputMode>(() => {
    try {
      return localStorage.getItem(LS_INPUT_MODE) === 'mouse' ? 'mouse' : 'touch';
    } catch {
      return 'touch';
    }
  });

  const [sessions, setSessions] = useState<WebRtcSession[]>([]);
  const [sessionTick, setSessionTick] = useState<number>(0);
  const sessionsRef = useRef<WebRtcSession[]>(sessions);
  sessionsRef.current = sessions;

  const bumpSessions = useCallback(() => {
    setSessionTick((n) => n + 1);
  }, []);

  const clearAuth = useCallback(() => {
    setToken('');
    setUser(null);
    setDevices([]);
    setSelectedDeviceId(null);
    try {
      localStorage.removeItem(LS_TOKEN);
    } catch {
      // ignore
    }
  }, []);

  const refreshDevicesList = useCallback(
    async (tok: string) => {
      if (!tok) return;
      try {
        const list = await listDevices(tok);
        setDevices(list);
        setDevicesError('');
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) {
          clearAuth();
        } else {
          setDevicesError(err instanceof Error ? err.message : String(err));
        }
      }
    },
    [clearAuth]
  );

  const refreshCurrentUser = useCallback(async () => {
    if (!token) return;
    try {
      const me = await fetchMe(token);
      setUser(me);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        clearAuth();
      }
    }
  }, [token, clearAuth]);

  // Boot: detect serverMode, registration mode, relay info, and verify saved token
  useEffect(() => {
    let cancelled = false;
    (async () => {
      const health = await fetchHealthInfo();
      if (cancelled) return;
      setServerMode(health.serverMode);
      setRegistrationMode(health.registration_mode || 'open');
      setRelayEnabled(Boolean(health.relay_enabled));

      const params = new URLSearchParams(window.location.search);
      if (!health.serverMode) {
        setHomeSection('connect');
        setAuthHydrating(false);
        return;
      }

      if (params.get('address') || params.get('code')) {
        setHomeSection('connect');
      }

      const [rInfo, meResult] = await Promise.all([
        fetchRelayInfo(),
        token && !guestCode
          ? fetchMe(token)
              .then((me) => ({ ok: true as const, me }))
              .catch((err: unknown) => ({ ok: false as const, err }))
          : Promise.resolve(null),
      ]);
      if (cancelled) return;

      const enabled = Boolean(rInfo.enabled || health.relay_enabled);
      setRelayEnabled(enabled);
      setRelayMode(rInfo.mode || (enabled ? 'iroh' : 'disabled'));
      setRelayAddr(rInfo.iroh_relay_url ?? rInfo.relay_addr ?? null);

      if (meResult) {
        if (meResult.ok) {
          setUser(meResult.me);
          setAuthHydrating(false);
          await refreshDevicesList(token);
        } else {
          if (meResult.err instanceof ApiError && meResult.err.status === 401) {
            clearAuth();
          }
          setAuthHydrating(false);
        }
      } else {
        setAuthHydrating(false);
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Periodic device list sync when signed in on Home
  useEffect(() => {
    if (!serverMode || !user || !token || activeTab !== 'home' || guestCode) return;
    const id = window.setInterval(() => {
      if (!document.hidden) {
        void refreshDevicesList(token);
      }
    }, 15000);
    return () => window.clearInterval(id);
  }, [serverMode, user, token, activeTab, guestCode, refreshDevicesList]);

  // Apply theme preference and track OS color-scheme changes in "system" mode
  useEffect(() => {
    applyThemePreference(theme);
    if (theme !== 'system' || typeof window === 'undefined' || !window.matchMedia) return;
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    const onChange = () => applyThemePreference('system');
    if (typeof mq.addEventListener === 'function') {
      mq.addEventListener('change', onChange);
      return () => mq.removeEventListener('change', onChange);
    }
    mq.addListener(onChange);
    return () => mq.removeListener(onChange);
  }, [theme]);

  // Body dark background class while in-session
  useEffect(() => {
    document.body.classList.toggle('in-session', activeTab !== 'home');
  }, [activeTab]);

  // Cleanup all sessions on page unload
  useEffect(() => {
    const onUnload = () => {
      sessionsRef.current.forEach((s) => s.close());
    };
    window.addEventListener('beforeunload', onUnload);
    return () => window.removeEventListener('beforeunload', onUnload);
  }, []);

  const handleChangeLocale = (next: LocaleCode) => {
    saveLocale(next);
    setLocale(next);
  };

  const handleCycleTheme = () => {
    setTheme((prev) => {
      const next = nextThemePreference(prev);
      saveThemePreference(next);
      return next;
    });
  };

  const handleChangeInputMode = (next: InputMode) => {
    setInputMode(next);
    try {
      localStorage.setItem(LS_INPUT_MODE, next);
    } catch {
      // ignore
    }
  };

  const handleUpdateConnectForm = (patch: Partial<ConnectFormState>) => {
    setConnectForm((prev) => {
      const next = { ...prev, ...patch };
      saveQualityPrefs({
        resolutionPreset: next.resolutionPreset,
        codec: next.codec,
        maxFps: next.maxFps,
        bitrateMbps: next.bitrateMbps,
      });
      return next;
    });
  };

  const startSession = (opts: {
    title: string;
    address: string;
    code: string;
    directHost: boolean;
    authToken?: string;
    guestToken?: string;
    deviceId?: string;
    forceViewOnly?: boolean;
  }) => {
    const cleanAddr = opts.address.trim();
    const cleanCode = opts.code.trim();
    if (!opts.directHost && !cleanAddr && !opts.deviceId) {
      setConnectForm((prev) => ({ ...prev, notice: t('errEnterAddress'), noticeIsError: true }));
      return;
    }
    if (!cleanCode && !opts.guestToken && !opts.deviceId) {
      setConnectForm((prev) => ({ ...prev, notice: t('errEnterCode'), noticeIsError: true }));
      return;
    }
    setConnectForm((prev) => ({ ...prev, notice: '', noticeIsError: false }));
    if (cleanAddr && !opts.guestToken) {
      try {
        localStorage.setItem(LS_LAST_ADDR, cleanAddr);
      } catch {
        // ignore
      }
    }

    const session = new WebRtcSession({
      title: opts.title || cleanAddr || window.location.host || 'Host',
      address: cleanAddr,
      code: cleanCode,
      directHost: opts.directHost,
      authToken: opts.authToken,
      guestToken: opts.guestToken,
      deviceId: opts.deviceId,
      forceViewOnly: opts.forceViewOnly,
      resolutionPreset: connectForm.resolutionPreset,
      codec: connectForm.codec,
      maxFps: connectForm.maxFps,
      bitrateMbps: connectForm.bitrateMbps,
      onUpdate: bumpSessions,
    });
    // Unlock audio immediately inside user click/tap gesture
    void session.audio.unlock();

    setSessions((prev) => [...prev, session]);
    setActiveTab(session.id);
    void session.connect();
  };

  const handleConnectDevice = async (device: DeviceRecord) => {
    setDevicesError('');
    setApprovalNotice('');
    if (!device.online) {
      setDevicesError(t('errDeviceOffline'));
      return;
    }
    if (!device.sharing) {
      setDevicesError(t('errDeviceNotSharing'));
      return;
    }
    const cleanAddress = (device.host_address || '').trim();
    if (!cleanAddress && !device.control_connected) {
      setDevicesError(t('errDeviceNoAddress'));
      return;
    }

    // Shared device with require_approval needs host approval first
    if (!isOwnedDevice(device) && device.require_approval && token) {
      setApprovalNotice(t('waitingHostApproval'));
      try {
        const approval = await requestHostApproval(device.device_id, {
          token,
          viewerLabel: user ? `@${user.username}` : 'Viewer',
        });
        setApprovalNotice('');
        if (!approval.approved) {
          setDevicesError(approval.reason || t('hostApprovalDenied'));
          return;
        }
      } catch (err) {
        setApprovalNotice('');
        setDevicesError(err instanceof Error ? err.message : String(err));
        return;
      }
    }

    const cleanCode = (device.pairing_code || '').trim();
    if (!cleanCode && isOwnedDevice(device) && !device.control_connected) {
      setConnectForm((prev) => ({
        ...prev,
        address: cleanAddress,
        code: '',
        notice: t('errDeviceNoCode'),
        noticeIsError: true,
      }));
      setHomeSection('connect');
      return;
    }

    startSession({
      title: device.name || cleanAddress || device.device_id,
      address: cleanAddress,
      code: cleanCode,
      directHost: false,
      authToken: token || undefined,
      deviceId: device.device_id,
      forceViewOnly: device.view_only,
    });
  };

  const handleStartGuestSession = (redeem: GuestRedeemResponse) => {
    startSession({
      title: redeem.device_name || 'Guest',
      address: (redeem.host_address || '').trim(),
      code: (redeem.pairing_code || '').trim(),
      directHost: false,
      guestToken: redeem.guest_token,
      deviceId: redeem.device_id,
      forceViewOnly: redeem.view_only || redeem.permission === 'view_only',
    });
  };

  const handleExitGuestMode = () => {
    setGuestCode(null);
    try {
      const url = new URL(window.location.href);
      url.searchParams.delete('guest');
      window.history.replaceState({}, '', url.pathname + url.search);
    } catch {
      // ignore
    }
    if (token && !user) {
      void fetchMe(token)
        .then((me) => {
          setUser(me);
          return refreshDevicesList(token);
        })
        .catch(() => clearAuth());
    }
  };

  const handleDeviceUpdated = (updated: DeviceRecord) => {
    setDevices((prev) => prev.map((d) => (d.device_id === updated.device_id ? updated : d)));
  };

  const handleDeleteDevice = async (deviceId: string) => {
    if (!token) return;
    try {
      await removeDevice(token, deviceId);
      setDevices((prev) => prev.filter((d) => d.device_id !== deviceId));
      if (selectedDeviceId === deviceId) {
        setSelectedDeviceId(null);
        setHomeSection('devices');
      }
    } catch (err) {
      setDevicesError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSubmitAuth = async () => {
    const username = authForm.username.trim();
    if (!username) {
      setAuthForm((prev) => ({ ...prev, error: t('errEnterUsername') }));
      return;
    }
    if (!authForm.password) {
      setAuthForm((prev) => ({ ...prev, error: t('errEnterPassword') }));
      return;
    }
    setAuthForm((prev) => ({ ...prev, busy: true, error: '' }));
    try {
      const authSess =
        authForm.mode === 'register'
          ? await register(username, authForm.password, authForm.displayName, authForm.inviteCode)
          : await login(username, authForm.password, authForm.totpCode);
      setToken(authSess.token);
      setUser(authSess.user);
      try {
        localStorage.setItem(LS_TOKEN, authSess.token);
      } catch {
        // ignore
      }
      setAuthForm((prev) => ({
        ...prev,
        password: '',
        totpCode: '',
        totpRequired: false,
        inviteCode: '',
        busy: false,
        error: '',
      }));
      setHomeSection('devices');
      await refreshDevicesList(authSess.token);
    } catch (err) {
      if (err instanceof ApiError && err.totpRequired) {
        setAuthForm((prev) => ({
          ...prev,
          busy: false,
          totpRequired: true,
          error: err.message,
        }));
      } else {
        setAuthForm((prev) => ({
          ...prev,
          busy: false,
          error: err instanceof Error ? err.message : String(err),
        }));
      }
    }
  };

  const handleSignOut = async () => {
    const tok = token;
    clearAuth();
    if (tok && serverMode) {
      await logout(tok);
    }
  };

  const handleCloseSession = (id: number) => {
    setSessions((prev) => {
      const idx = prev.findIndex((s) => s.id === id);
      if (idx < 0) return prev;
      prev[idx].close();
      const next = prev.filter((s) => s.id !== id);
      if (activeTab === id) {
        const fallback = next[idx] || next[idx - 1];
        setActiveTab(fallback ? fallback.id : 'home');
      }
      return next;
    });
  };

  const activeSession =
    activeTab === 'home' ? null : sessions.find((s) => s.id === activeTab) || null;

  return (
    <div className="app-shell">
      <TopBar
        locale={locale}
        theme={theme}
        t={t}
        serverMode={serverMode}
        guestMode={Boolean(guestCode)}
        activeTab={activeTab}
        sessions={sessions}
        onSelectHome={() => {
          activeSession?.sendRelease();
          setActiveTab('home');
        }}
        onSelectSession={(id) => {
          if (activeTab !== id) activeSession?.sendRelease();
          setActiveTab(id);
        }}
        onCloseSession={handleCloseSession}
        onNewConnection={() => {
          activeSession?.sendRelease();
          setHomeSection('connect');
          setActiveTab('home');
        }}
        onCycleTheme={handleCycleTheme}
        onChangeLocale={handleChangeLocale}
      />

      {activeSession ? (
        <SessionView
          session={activeSession}
          version={sessionTick}
          t={t}
          inputMode={inputMode}
          onChangeInputMode={handleChangeInputMode}
          onSaveQualityPref={(patch) => handleUpdateConnectForm(patch)}
          onSelectHome={() => {
            activeSession.sendRelease();
            setActiveTab('home');
          }}
          onCloseTab={() => handleCloseSession(activeSession.id)}
        />
      ) : guestCode ? (
        <GuestLanding
          t={t}
          guestCode={guestCode}
          connectForm={connectForm}
          onUpdateConnectForm={handleUpdateConnectForm}
          onStartGuestSession={handleStartGuestSession}
          onExitGuestMode={handleExitGuestMode}
        />
      ) : (
        <HomeWorkspace
          t={t}
          serverMode={serverMode}
          registrationMode={registrationMode}
          relayEnabled={relayEnabled}
          relayMode={relayMode}
          relayAddr={relayAddr}
          section={homeSection}
          selectedDeviceId={selectedDeviceId}
          token={token}
          authHydrating={authHydrating}
          user={user}
          devices={devices}
          devicesError={devicesError}
          approvalNotice={approvalNotice}
          connectForm={connectForm}
          authForm={authForm}
          onSelectSection={(sec, devId) => {
            setHomeSection(sec);
            setSelectedDeviceId(devId ?? null);
            setDevicesError('');
            setApprovalNotice('');
          }}
          onRefreshDevices={() => void refreshDevicesList(token)}
          onRefreshUser={refreshCurrentUser}
          onDeviceUpdated={handleDeviceUpdated}
          onConnectDevice={(d) => void handleConnectDevice(d)}
          onDeleteDevice={(id) => void handleDeleteDevice(id)}
          onUpdateConnectForm={handleUpdateConnectForm}
          onSubmitConnect={() =>
            startSession({
              title: serverMode
                ? connectForm.address.trim()
                : window.location.host || 'Host',
              address: connectForm.address,
              code: connectForm.code,
              directHost: !serverMode,
              authToken: serverMode && token ? token : undefined,
            })
          }
          onUpdateAuthForm={(patch) => setAuthForm((prev) => ({ ...prev, ...patch }))}
          onSubmitAuth={() => void handleSubmitAuth()}
          onSignOut={() => void handleSignOut()}
        />
      )}
    </div>
  );
};
