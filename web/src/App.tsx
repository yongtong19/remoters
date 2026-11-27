import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  AccountUser,
  ApiError,
  DeviceRecord,
  detectServerMode,
  fetchMe,
  listDevices,
  login,
  logout,
  register,
  removeDevice,
} from './api';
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

  const t = useCallback((key: StringKey) => translate(locale, key), [locale]);

  const [serverMode, setServerMode] = useState<boolean>(true);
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
  const [user, setUser] = useState<AccountUser | null>(null);
  const [devices, setDevices] = useState<DeviceRecord[]>([]);
  const [devicesError, setDevicesError] = useState<string>('');

  const [authForm, setAuthForm] = useState<AuthFormState>({
    mode: 'signin',
    username: '',
    displayName: '',
    password: '',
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

  // Boot: detect serverMode vs standalone host + verify saved token
  useEffect(() => {
    let cancelled = false;
    (async () => {
      const isServer = await detectServerMode();
      if (cancelled) return;
      setServerMode(isServer);
      const params = new URLSearchParams(window.location.search);
      if (!isServer) {
        setHomeSection('connect');
        return;
      }
      if (params.get('address') || params.get('code')) {
        setHomeSection('connect');
      }
      if (token) {
        try {
          const me = await fetchMe(token);
          if (cancelled) return;
          setUser(me);
          await refreshDevicesList(token);
        } catch (err) {
          if (!cancelled && err instanceof ApiError && err.status === 401) {
            clearAuth();
          }
        }
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Periodic device list sync when signed in on Home
  useEffect(() => {
    if (!serverMode || !user || !token || activeTab !== 'home') return;
    const id = window.setInterval(() => {
      if (!document.hidden) {
        void refreshDevicesList(token);
      }
    }, 15000);
    return () => window.clearInterval(id);
  }, [serverMode, user, token, activeTab, refreshDevicesList]);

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
  }) => {
    const cleanAddr = opts.address.trim();
    const cleanCode = opts.code.trim();
    if (!opts.directHost && !cleanAddr) {
      setConnectForm((prev) => ({ ...prev, notice: t('errEnterAddress'), noticeIsError: true }));
      return;
    }
    if (!cleanCode) {
      setConnectForm((prev) => ({ ...prev, notice: t('errEnterCode'), noticeIsError: true }));
      return;
    }
    setConnectForm((prev) => ({ ...prev, notice: '', noticeIsError: false }));
    if (cleanAddr) {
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

  const handleConnectDevice = (device: DeviceRecord) => {
    if (!device.online) {
      setDevicesError(t('errDeviceOffline'));
      return;
    }
    if (!device.sharing) {
      setDevicesError(t('errDeviceNotSharing'));
      return;
    }
    if (!device.host_address || !device.host_address.trim()) {
      setDevicesError(t('errDeviceNoAddress'));
      return;
    }
    if (!device.pairing_code || !device.pairing_code.trim()) {
      setConnectForm((prev) => ({
        ...prev,
        address: device.host_address!.trim(),
        code: '',
        notice: t('errDeviceNoCode'),
        noticeIsError: true,
      }));
      setHomeSection('connect');
      return;
    }
    startSession({
      title: device.name || device.host_address,
      address: device.host_address.trim(),
      code: device.pairing_code.trim(),
      directHost: false,
    });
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
          ? await register(username, authForm.password, authForm.displayName)
          : await login(username, authForm.password);
      setToken(authSess.token);
      setUser(authSess.user);
      try {
        localStorage.setItem(LS_TOKEN, authSess.token);
      } catch {
        // ignore
      }
      setAuthForm((prev) => ({ ...prev, password: '', busy: false, error: '' }));
      setHomeSection('devices');
      await refreshDevicesList(authSess.token);
    } catch (err) {
      setAuthForm((prev) => ({
        ...prev,
        busy: false,
        error: err instanceof Error ? err.message : String(err),
      }));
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
        t={t}
        serverMode={serverMode}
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
          onCloseTab={() => handleCloseSession(activeSession.id)}
        />
      ) : (
        <HomeWorkspace
          t={t}
          serverMode={serverMode}
          section={homeSection}
          selectedDeviceId={selectedDeviceId}
          user={user}
          devices={devices}
          devicesError={devicesError}
          connectForm={connectForm}
          authForm={authForm}
          onSelectSection={(sec, devId) => {
            setHomeSection(sec);
            setSelectedDeviceId(devId ?? null);
            setDevicesError('');
          }}
          onRefreshDevices={() => void refreshDevicesList(token)}
          onConnectDevice={handleConnectDevice}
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
