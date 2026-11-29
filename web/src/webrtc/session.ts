import { fetchIceServers } from '../api';
import { PcmAudioPlayer } from './audio';
import {
  CodecChoice,
  PROTO_READY,
  ResolutionPreset,
  encodeButton,
  encodeDisconnect,
  encodeKey,
  encodeMove,
  encodeRelease,
  encodeScroll,
  resolveResolutionPreset,
} from './protocol';

export type SessionStatus = 'connecting' | 'live' | 'closed';

export interface SessionStats {
  iceState: string;
  connState: string;
  ctrlState: string;
  audioState: string;
  codec: string;
  width: number;
  height: number;
  fps: number;
  bitrateMbps: number;
  rttMs: number | null;
  jitterMs: number | null;
}

export interface LogEntry {
  ts: string;
  msg: string;
  isErr: boolean;
}

export interface SessionOptions {
  title: string;
  address: string;
  code: string;
  directHost: boolean;
  authToken?: string;
  guestToken?: string;
  deviceId?: string;
  forceViewOnly?: boolean;
  resolutionPreset: ResolutionPreset;
  codec: CodecChoice;
  maxFps: number | null;
  bitrateMbps: number | null;
  onUpdate: () => void;
}

interface OfferResponse {
  sdp?: string;
  format?: {
    codec?: string;
    width?: number;
    height?: number;
    fps?: number;
    hdr?: boolean;
  };
  can_control?: boolean;
  error?: string;
}

let nextSessionId = 1;

export class WebRtcSession {
  public readonly id: number;
  public readonly title: string;
  public readonly address: string;
  public readonly code: string;
  public readonly directHost: boolean;
  private readonly authToken?: string;
  private readonly guestToken?: string;
  private readonly deviceId?: string;
  private readonly forceViewOnly: boolean;

  public resolutionPreset: ResolutionPreset;
  public codec: CodecChoice;
  public maxFps: number | null;
  public bitrateMbps: number | null;

  public status: SessionStatus = 'connecting';
  public closedError: string | null = null;
  public reoffering = false;
  public canControl = false;
  public stream: MediaStream | null = null;
  public readonly audio: PcmAudioPlayer;

  public stats: SessionStats = {
    iceState: 'new',
    connState: 'new',
    ctrlState: 'closed',
    audioState: 'closed',
    codec: '—',
    width: 0,
    height: 0,
    fps: 0,
    bitrateMbps: 0,
    rttMs: null,
    jitterMs: null,
  };

  public logs: LogEntry[] = [];

  private pc: RTCPeerConnection | null = null;
  private controlDc: RTCDataChannel | null = null;
  private audioDc: RTCDataChannel | null = null;
  private statsTimer: number | null = null;
  private lastBytes = 0;
  private lastBytesTs = 0;
  private connectEpoch = 0;
  private readonly onUpdate: () => void;

  constructor(opts: SessionOptions) {
    this.id = nextSessionId++;
    this.title = opts.title || opts.address || window.location.host || 'Host';
    this.address = opts.address;
    this.code = opts.code;
    this.directHost = opts.directHost;
    this.authToken = opts.authToken;
    this.guestToken = opts.guestToken;
    this.deviceId = opts.deviceId;
    this.forceViewOnly = Boolean(opts.forceViewOnly);
    this.resolutionPreset = opts.resolutionPreset;
    this.codec = opts.codec;
    this.maxFps = opts.maxFps;
    this.bitrateMbps = opts.bitrateMbps;
    this.onUpdate = opts.onUpdate;
    this.audio = new PcmAudioPlayer(() => this.onUpdate());
  }

  public log(msg: string, isErr = false): void {
    const d = new Date();
    const pad2 = (n: number) => String(n).padStart(2, '0');
    const pad3 = (n: number) => String(n).padStart(3, '0');
    const ts = `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}.${pad3(d.getMilliseconds())}`;
    this.logs.push({ ts, msg, isErr });
    if (this.logs.length > 10) this.logs.shift();
    this.onUpdate();
  }

  public async connect(): Promise<void> {
    const epoch = ++this.connectEpoch;
    this.status = 'connecting';
    this.closedError = null;
    this.reoffering = false;
    this.log(
      `Connecting (${this.directHost ? '/api/webrtc/offer' : this.address || this.deviceId || 'device'})…`
    );
    this.onUpdate();

    try {
      await this.openPeer(epoch);
    } catch (err) {
      if (epoch !== this.connectEpoch) return;
      const msg = err instanceof Error ? err.message : String(err);
      this.status = 'closed';
      this.closedError = msg;
      this.log(`Error: ${msg}`, true);
      this.teardownPeer(false);
      this.onUpdate();
    }
  }

  public async reoffer(): Promise<void> {
    if (this.status === 'closed') {
      return this.connect();
    }
    const epoch = ++this.connectEpoch;
    this.reoffering = true;
    this.log(`Re-offering (${this.resolutionPreset}, fps=${this.maxFps ?? 'auto'})…`);
    this.onUpdate();

    this.teardownPeer(true);
    await new Promise((r) => window.setTimeout(r, 140));
    if (epoch !== this.connectEpoch) return;

    try {
      await this.openPeer(epoch);
      if (epoch === this.connectEpoch) {
        this.reoffering = false;
        this.onUpdate();
      }
    } catch (err) {
      if (epoch !== this.connectEpoch) return;
      this.reoffering = false;
      this.status = 'closed';
      this.closedError = err instanceof Error ? err.message : String(err);
      this.log(`Re-offer failed: ${this.closedError}`, true);
      this.teardownPeer(false);
      this.onUpdate();
    }
  }

  private async openPeer(epoch: number): Promise<void> {
    let iceServers: RTCIceServer[] = [];
    if (!this.directHost) {
      iceServers = await fetchIceServers({
        authToken: this.authToken,
        guestToken: this.guestToken,
      });
      if (epoch !== this.connectEpoch) return;
      if (iceServers.length > 0) {
        this.log(`ICE servers ready (${iceServers.length})`);
      }
    }

    const pc = new RTCPeerConnection({ iceServers });
    this.pc = pc;
    this.lastBytes = 0;
    this.lastBytesTs = 0;

    const transceiver = pc.addTransceiver('video', { direction: 'recvonly' });
    this.applyCodecPreference(transceiver);

    const controlDc = pc.createDataChannel('remoters-control', { ordered: true });
    controlDc.binaryType = 'arraybuffer';
    this.controlDc = controlDc;

    const audioDc = pc.createDataChannel('remoters-audio', {
      ordered: false,
      maxRetransmits: 0,
    });
    audioDc.binaryType = 'arraybuffer';
    this.audioDc = audioDc;

    this.wirePeerEvents(pc, controlDc, audioDc, epoch);

    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    this.log('Waiting for ICE gathering…');

    await this.waitIceGathering(pc, iceServers.length > 0 ? 2500 : 1500);
    if (epoch !== this.connectEpoch) {
      pc.close();
      return;
    }

    const localSdp = pc.localDescription?.sdp || offer.sdp || '';
    const dims = resolveResolutionPreset(this.resolutionPreset);
    const endpoint = this.directHost ? '/api/webrtc/offer' : '/api/v1/webrtc/offer';
    const payload: Record<string, unknown> = {
      code: this.code,
      sdp: localSdp,
      width: dims.width,
      height: dims.height,
      max_fps: this.maxFps,
      codec: this.codec,
      bitrate_mbps: this.bitrateMbps,
    };
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    if (!this.directHost) {
      if (this.address) payload.address = this.address;
      if (this.deviceId) payload.device_id = this.deviceId;
      if (this.guestToken) payload.guest_token = this.guestToken;
      if (this.authToken) headers.Authorization = `Bearer ${this.authToken}`;
    }

    this.log(
      `POST ${endpoint} (${dims.width ? `${dims.width}x${dims.height}` : 'auto'}, ${this.codec})`
    );
    const res = await fetch(endpoint, {
      method: 'POST',
      headers,
      body: JSON.stringify(payload),
    });
    const text = await res.text();
    let data: OfferResponse | null = null;
    try {
      data = text ? (JSON.parse(text) as OfferResponse) : null;
    } catch {
      data = null;
    }

    if (epoch !== this.connectEpoch) {
      pc.close();
      return;
    }

    if (!res.ok) {
      throw new Error(data?.error || `HTTP ${res.status} ${res.statusText}`);
    }
    if (!data?.sdp) {
      throw new Error('Signaling response missing SDP answer.');
    }

    this.canControl = !!data.can_control && !this.forceViewOnly;
    if (data.format) {
      this.stats.codec = String(data.format.codec || '—').toUpperCase();
      this.stats.width = data.format.width || 0;
      this.stats.height = data.format.height || 0;
      this.log(
        `Answer OK: ${this.stats.codec} ${this.stats.width}×${this.stats.height}@${data.format.fps ?? '?'} ctrl=${this.canControl}`
      );
    } else {
      this.log(`Answer OK (ctrl=${this.canControl})`);
    }

    await pc.setRemoteDescription({ type: 'answer', sdp: data.sdp });
    this.startStatsLoop(epoch);
  }

  private applyCodecPreference(transceiver: RTCRtpTransceiver): void {
    if (this.codec === 'auto') return;
    if (typeof transceiver.setCodecPreferences !== 'function') return;
    if (typeof RTCRtpReceiver === 'undefined' || typeof RTCRtpReceiver.getCapabilities !== 'function') {
      return;
    }
    try {
      const caps = RTCRtpReceiver.getCapabilities('video');
      if (!caps?.codecs?.length) return;
      const want = this.codec === 'hevc' ? ['video/h265', 'video/hevc'] : ['video/h264'];
      const preferred: RTCRtpCodec[] = [];
      const rest: RTCRtpCodec[] = [];
      for (const c of caps.codecs) {
        if (want.includes((c.mimeType || '').toLowerCase())) {
          preferred.push(c);
        } else {
          rest.push(c);
        }
      }
      if (preferred.length > 0) {
        transceiver.setCodecPreferences(preferred.concat(rest));
      }
    } catch {
      // Ignore if browser rejects codec preference reordering
    }
  }

  private waitIceGathering(pc: RTCPeerConnection, timeoutMs: number): Promise<void> {
    if (pc.iceGatheringState === 'complete') return Promise.resolve();
    return new Promise((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        window.clearTimeout(timer);
        pc.removeEventListener('icegatheringstatechange', onChange);
        pc.removeEventListener('icecandidate', onCand);
        resolve();
      };
      const onChange = () => {
        if (pc.iceGatheringState === 'complete') finish();
      };
      const onCand = (ev: RTCPeerConnectionIceEvent) => {
        if (!ev.candidate) finish();
      };
      const timer = window.setTimeout(() => {
        this.log('ICE gather timeout (proceeding with collected candidates)');
        finish();
      }, timeoutMs);
      pc.addEventListener('icegatheringstatechange', onChange);
      pc.addEventListener('icecandidate', onCand);
    });
  }

  private wirePeerEvents(
    pc: RTCPeerConnection,
    controlDc: RTCDataChannel,
    audioDc: RTCDataChannel,
    epoch: number
  ): void {
    const isActive = () => epoch === this.connectEpoch && this.pc === pc;

    pc.oniceconnectionstatechange = () => {
      if (!isActive()) return;
      this.stats.iceState = pc.iceConnectionState;
      this.log(`ICE: ${pc.iceConnectionState}`);
      if (pc.iceConnectionState === 'connected' || pc.iceConnectionState === 'completed') {
        this.status = 'live';
        this.reoffering = false;
        this.onUpdate();
      } else if (pc.iceConnectionState === 'failed' || pc.iceConnectionState === 'closed') {
        this.status = 'closed';
        if (!this.closedError) this.closedError = `ICE ${pc.iceConnectionState}`;
        this.onUpdate();
      }
    };

    pc.onconnectionstatechange = () => {
      if (!isActive()) return;
      this.stats.connState = pc.connectionState;
      this.log(`Peer: ${pc.connectionState}`);
      if (pc.connectionState === 'connected') {
        this.status = 'live';
        this.reoffering = false;
        this.onUpdate();
      } else if (pc.connectionState === 'failed' || pc.connectionState === 'closed') {
        this.status = 'closed';
        if (!this.closedError) this.closedError = `Connection ${pc.connectionState}`;
        this.onUpdate();
      }
    };

    pc.ontrack = (ev) => {
      if (!isActive()) return;
      const receiver = ev.receiver as RTCRtpReceiver & {
        playoutDelayHint?: number;
        jitterBufferTarget?: number;
      };
      if (receiver) {
        try {
          if ('playoutDelayHint' in receiver) receiver.playoutDelayHint = 0;
        } catch {
          // ignore
        }
        try {
          if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = 0;
        } catch {
          // ignore
        }
      }
      this.stream = (ev.streams && ev.streams[0]) || new MediaStream([ev.track]);
      this.status = 'live';
      this.reoffering = false;
      this.log(`Video track received (${ev.track.kind})`);
      this.onUpdate();
    };

    controlDc.onopen = () => {
      if (!isActive()) return;
      this.stats.ctrlState = 'open';
      this.log('DC remoters-control open');
      this.requestKeyframe();
      this.onUpdate();
    };

    controlDc.onclose = () => {
      if (!isActive()) return;
      this.stats.ctrlState = 'closed';
      this.log('DC remoters-control closed');
      if (this.status === 'live' && !this.reoffering) {
        this.status = 'closed';
        this.onUpdate();
      }
    };

    controlDc.onerror = () => {
      if (!isActive()) return;
      this.log('DC remoters-control error', true);
    };

    controlDc.onmessage = (ev) => {
      if (!isActive()) return;
      if (ev.data instanceof ArrayBuffer) {
        const bytes = new Uint8Array(ev.data);
        if (bytes.length === 2 && bytes[0] === PROTO_READY) {
          this.canControl = bytes[1] === 1 && !this.forceViewOnly;
          this.status = 'live';
          this.log(`Host READY (can_control=${this.canControl})`);
          this.onUpdate();
        }
      } else if (typeof ev.data === 'string') {
        try {
          const msg = JSON.parse(ev.data) as { type?: string; text?: string };
          if (msg.type === 'clipboard' && typeof msg.text === 'string') {
            navigator.clipboard?.writeText(msg.text).catch(() => {});
          }
        } catch {
          // ignore malformed json
        }
      }
    };

    audioDc.onopen = () => {
      if (!isActive()) return;
      this.stats.audioState = 'open';
      this.log('DC remoters-audio open');
      this.onUpdate();
    };

    audioDc.onclose = () => {
      if (!isActive()) return;
      this.stats.audioState = 'closed';
      this.onUpdate();
    };

    audioDc.onmessage = (ev) => {
      if (!isActive()) return;
      if (ev.data instanceof ArrayBuffer) {
        this.audio.pushPacket(ev.data);
      } else if (ev.data instanceof Blob) {
        ev.data
          .arrayBuffer()
          .then((buf) => {
            if (isActive()) this.audio.pushPacket(buf);
          })
          .catch(() => {});
      }
    };
  }

  private startStatsLoop(epoch: number): void {
    if (this.statsTimer !== null) window.clearInterval(this.statsTimer);
    this.statsTimer = window.setInterval(async () => {
      if (epoch !== this.connectEpoch || !this.pc) return;
      try {
        const report = await this.pc.getStats();
        let videoInbound: Record<string, unknown> | null = null;
        let activePair: Record<string, unknown> | null = null;
        const codecs = new Map<string, { mimeType?: string }>();

        report.forEach((stat) => {
          const s = stat as Record<string, unknown>;
          if (s.type === 'codec' && typeof s.id === 'string') {
            codecs.set(s.id, s as { mimeType?: string });
          }
          if (s.type === 'inbound-rtp' && (s.kind === 'video' || s.mediaType === 'video')) {
            videoInbound = s;
          }
          if (s.type === 'candidate-pair' && (s.nominated || s.state === 'succeeded')) {
            if (!activePair || s.nominated) activePair = s;
          }
        });

        if (videoInbound) {
          const v = videoInbound as Record<string, unknown>;
          if (typeof v.framesPerSecond === 'number') {
            this.stats.fps = v.framesPerSecond;
          }
          if (typeof v.frameWidth === 'number' && v.frameWidth > 0 && typeof v.frameHeight === 'number') {
            this.stats.width = v.frameWidth;
            this.stats.height = v.frameHeight;
          }
          if (typeof v.jitter === 'number') {
            this.stats.jitterMs = Math.round(v.jitter * 10000) / 10;
          }
          if (typeof v.codecId === 'string') {
            const c = codecs.get(v.codecId);
            if (c?.mimeType) {
              this.stats.codec = c.mimeType.replace(/^video\//i, '').toUpperCase();
            }
          }
          const now = typeof v.timestamp === 'number' ? v.timestamp : performance.now();
          const bytes = typeof v.bytesReceived === 'number' ? v.bytesReceived : 0;
          if (this.lastBytesTs > 0 && now > this.lastBytesTs && bytes >= this.lastBytes) {
            const dtSec = (now - this.lastBytesTs) / 1000;
            this.stats.bitrateMbps = ((bytes - this.lastBytes) * 8) / dtSec / 1_000_000;
          }
          this.lastBytes = bytes;
          this.lastBytesTs = now;
        }

        if (activePair) {
          const p = activePair as Record<string, unknown>;
          if (typeof p.currentRoundTripTime === 'number') {
            this.stats.rttMs = Math.round(p.currentRoundTripTime * 10000) / 10;
          }
        }
        this.onUpdate();
      } catch {
        // ignore transient stats failures
      }
    }, 1000);
  }

  public sendBinary(buf: ArrayBuffer): void {
    if (!this.canControl) return;
    if (this.controlDc && this.controlDc.readyState === 'open') {
      try {
        this.controlDc.send(buf);
      } catch {
        // ignore
      }
    }
  }

  public sendJsonControl(obj: Record<string, unknown>): void {
    if (this.controlDc && this.controlDc.readyState === 'open') {
      try {
        this.controlDc.send(JSON.stringify(obj));
      } catch {
        // ignore
      }
    }
  }

  public requestKeyframe(): void {
    this.sendJsonControl({ type: 'keyframe' });
  }

  public setBitrate(mbps: number | null): void {
    this.bitrateMbps = mbps;
    this.sendJsonControl({ type: 'bitrate', mbps });
    this.log(`Bitrate -> ${mbps == null ? 'Auto' : `${mbps} Mbps`}`);
  }

  public sendMove(x: number, y: number): void {
    this.sendBinary(encodeMove(x, y));
  }

  public sendButton(x: number, y: number, btn: number, down: boolean): void {
    this.sendBinary(encodeButton(x, y, btn, down));
  }

  public sendKey(vk: number, down: boolean): void {
    this.sendBinary(encodeKey(vk, down));
  }

  public sendScroll(x: number, y: number, v: number, h: number): void {
    this.sendBinary(encodeScroll(x, y, v, h));
  }

  public sendRelease(): void {
    this.sendBinary(encodeRelease());
  }

  private teardownPeer(sendDisconnectMsg: boolean): void {
    if (this.statsTimer !== null) {
      window.clearInterval(this.statsTimer);
      this.statsTimer = null;
    }
    if (sendDisconnectMsg && this.controlDc && this.controlDc.readyState === 'open') {
      try {
        this.controlDc.send(encodeDisconnect());
      } catch {
        // ignore
      }
    }
    try {
      this.controlDc?.close();
    } catch {
      // ignore
    }
    try {
      this.audioDc?.close();
    } catch {
      // ignore
    }
    try {
      this.pc?.close();
    } catch {
      // ignore
    }
    this.controlDc = null;
    this.audioDc = null;
    this.pc = null;
    this.stats.ctrlState = 'closed';
    this.stats.audioState = 'closed';
  }

  public close(): void {
    this.connectEpoch++;
    this.teardownPeer(true);
    this.audio.close();
    this.stream = null;
    this.status = 'closed';
  }
}
