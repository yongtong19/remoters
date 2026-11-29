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

export const MAX_WEB_FILE_BYTES = 64 * 1024 * 1024;
const FILE_CHUNK_BYTES = 16 * 1024;
const FILE_DC_HIGH_WATER_BYTES = 256 * 1024;
const FILE_DC_LOW_WATER_BYTES = 64 * 1024;
const FILE_ACK_TIMEOUT_MS = 15_000;
const FILE_DONE_DISMISS_MS = 3_000;
const FILE_ERR_DISMISS_MS = 5_000;

export type FileTransferStatus = 'sending' | 'done' | 'error' | 'cancelled';

export interface FileTransferState {
  id: string;
  name: string;
  totalBytes: number;
  sentBytes: number;
  bytesPerSec: number;
  status: FileTransferStatus;
  savedPath?: string;
  error?: string;
}

interface FileAckMessage {
  type: 'file_ack';
  id: string;
  ok: boolean;
  saved_path?: string;
  error?: string;
}

function bytesToBase64(bytes: Uint8Array): string {
  const chunk = 0x8000;
  let binary = '';
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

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
  public fileTransfer: FileTransferState | null = null;

  private pc: RTCPeerConnection | null = null;
  private controlDc: RTCDataChannel | null = null;
  private audioDc: RTCDataChannel | null = null;
  private statsTimer: number | null = null;
  private lastBytes = 0;
  private lastBytesTs = 0;
  private connectEpoch = 0;
  private fileSeq = 0;
  private fileQueue: File[] = [];
  private fileSending = false;
  private activeFileAbort: {
    id: string;
    cancelled: boolean;
    resolveAck?: (ack: FileAckMessage) => void;
    earlyAck?: FileAckMessage;
  } | null = null;
  private fileDismissTimer: number | null = null;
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
    controlDc.bufferedAmountLowThreshold = FILE_DC_LOW_WATER_BYTES;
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
      if (this.activeFileAbort?.resolveAck) {
        const resolve = this.activeFileAbort.resolveAck;
        this.activeFileAbort.resolveAck = undefined;
        resolve({
          type: 'file_ack',
          id: this.activeFileAbort.id,
          ok: false,
          error: 'channel_closed',
        });
      }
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
          const msg = JSON.parse(ev.data) as {
            type?: string;
            text?: string;
            id?: string;
            ok?: boolean;
            saved_path?: string;
            error?: string;
          };
          if (msg.type === 'clipboard' && typeof msg.text === 'string') {
            navigator.clipboard?.writeText(msg.text).catch(() => {});
          } else if (msg.type === 'file_ack' && typeof msg.id === 'string') {
            this.handleFileAck({
              type: 'file_ack',
              id: msg.id,
              ok: Boolean(msg.ok),
              saved_path: msg.saved_path,
              error: msg.error,
            });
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

  private clearFileDismissTimer(): void {
    if (this.fileDismissTimer !== null) {
      window.clearTimeout(this.fileDismissTimer);
      this.fileDismissTimer = null;
    }
  }

  private scheduleFileDismiss(delayMs: number, transferId: string): void {
    this.clearFileDismissTimer();
    this.fileDismissTimer = window.setTimeout(() => {
      this.fileDismissTimer = null;
      if (this.fileTransfer && this.fileTransfer.id === transferId) {
        this.fileTransfer = null;
        this.onUpdate();
      }
    }, delayMs);
  }

  private handleFileAck(ack: FileAckMessage): void {
    const active = this.activeFileAbort;
    if (active && active.id === ack.id) {
      if (active.resolveAck) {
        const resolve = active.resolveAck;
        active.resolveAck = undefined;
        resolve(ack);
      } else {
        active.earlyAck = ack;
      }
    }
  }

  private waitForBackpressure(dc: RTCDataChannel, abortState: { cancelled: boolean }): Promise<boolean> {
    if (dc.readyState !== 'open' || abortState.cancelled) {
      return Promise.resolve(false);
    }
    if (dc.bufferedAmount <= FILE_DC_HIGH_WATER_BYTES) {
      return Promise.resolve(true);
    }
    return new Promise((resolve) => {
      let settled = false;
      const done = (ok: boolean) => {
        if (settled) return;
        settled = true;
        window.clearInterval(poll);
        dc.removeEventListener('bufferedamountlow', onLow);
        dc.removeEventListener('close', onClose);
        resolve(ok);
      };
      const onLow = () => {
        if (dc.bufferedAmount <= FILE_DC_HIGH_WATER_BYTES) done(true);
      };
      const onClose = () => done(false);
      const poll = window.setInterval(() => {
        if (abortState.cancelled || dc.readyState !== 'open') {
          done(false);
        } else if (dc.bufferedAmount <= FILE_DC_HIGH_WATER_BYTES) {
          done(true);
        }
      }, 25);
      dc.addEventListener('bufferedamountlow', onLow);
      dc.addEventListener('close', onClose);
    });
  }

  public sendFiles(files: FileList | File[]): void {
    const list = Array.from(files);
    if (list.length === 0) return;
    this.fileQueue.push(...list);
    if (!this.fileSending) {
      void this.drainFileQueue();
    }
  }

  public cancelFileTransfer(): void {
    this.fileQueue = [];
    const active = this.activeFileAbort;
    if (active && !active.cancelled) {
      active.cancelled = true;
      this.sendJsonControl({ type: 'file_cancel', id: active.id });
      if (active.resolveAck) {
        const resolve = active.resolveAck;
        active.resolveAck = undefined;
        resolve({ type: 'file_ack', id: active.id, ok: false, error: 'cancelled' });
      }
      if (this.fileTransfer && this.fileTransfer.id === active.id) {
        this.fileTransfer = {
          ...this.fileTransfer,
          status: 'cancelled',
          bytesPerSec: 0,
        };
        this.scheduleFileDismiss(1800, active.id);
        this.onUpdate();
      }
    } else if (this.fileTransfer) {
      this.dismissFileTransfer();
    }
  }

  public dismissFileTransfer(): void {
    this.clearFileDismissTimer();
    this.fileTransfer = null;
    this.onUpdate();
  }

  private async drainFileQueue(): Promise<void> {
    if (this.fileSending) return;
    this.fileSending = true;
    try {
      while (this.fileQueue.length > 0) {
        const next = this.fileQueue.shift();
        if (!next) break;
        await this.sendSingleFile(next);
      }
    } finally {
      this.fileSending = false;
    }
  }

  private async sendSingleFile(file: File): Promise<void> {
    const id = `wf-${this.id}-${++this.fileSeq}`;
    this.clearFileDismissTimer();

    if (!this.canControl) {
      this.fileTransfer = {
        id,
        name: file.name,
        totalBytes: file.size,
        sentBytes: 0,
        bytesPerSec: 0,
        status: 'error',
        error: 'view_only',
      };
      this.scheduleFileDismiss(FILE_ERR_DISMISS_MS, id);
      this.onUpdate();
      return;
    }

    const dc = this.controlDc;
    if (!dc || dc.readyState !== 'open') {
      this.fileTransfer = {
        id,
        name: file.name,
        totalBytes: file.size,
        sentBytes: 0,
        bytesPerSec: 0,
        status: 'error',
        error: 'channel_closed',
      };
      this.scheduleFileDismiss(FILE_ERR_DISMISS_MS, id);
      this.onUpdate();
      return;
    }

    if (file.size > MAX_WEB_FILE_BYTES) {
      this.fileTransfer = {
        id,
        name: file.name,
        totalBytes: file.size,
        sentBytes: 0,
        bytesPerSec: 0,
        status: 'error',
        error: 'too_large',
      };
      this.log(`File rejected (>64 MiB): ${file.name}`, true);
      this.scheduleFileDismiss(FILE_ERR_DISMISS_MS, id);
      this.onUpdate();
      return;
    }

    const abortState: {
      id: string;
      cancelled: boolean;
      resolveAck?: (ack: FileAckMessage) => void;
      earlyAck?: FileAckMessage;
    } = { id, cancelled: false };
    this.activeFileAbort = abortState;

    const startMs = performance.now();
    let lastUiMs = startMs;
    this.fileTransfer = {
      id,
      name: file.name,
      totalBytes: file.size,
      sentBytes: 0,
      bytesPerSec: 0,
      status: 'sending',
    };
    this.log(`Sending file: ${file.name} (${file.size} B)`);
    this.onUpdate();

    let fileStartSent = false;
    let finishedOnHost = false;
    try {
      dc.send(
        JSON.stringify({
          type: 'file_start',
          id,
          name: file.name,
          size: file.size,
        })
      );
      fileStartSent = true;

      let offset = 0;
      while (offset < file.size) {
        if (abortState.cancelled || abortState.earlyAck || dc.readyState !== 'open') {
          break;
        }
        const ok = await this.waitForBackpressure(dc, abortState);
        if (!ok || abortState.cancelled || abortState.earlyAck) {
          break;
        }
        const slice = file.slice(offset, Math.min(file.size, offset + FILE_CHUNK_BYTES));
        const buf = await slice.arrayBuffer();
        if (abortState.cancelled || abortState.earlyAck || dc.readyState !== 'open') {
          break;
        }
        const bytes = new Uint8Array(buf);
        dc.send(
          JSON.stringify({
            type: 'file_chunk',
            id,
            data: bytesToBase64(bytes),
          })
        );
        offset += bytes.length;

        const now = performance.now();
        if (now - lastUiMs >= 80 || offset >= file.size) {
          const elapsedSec = Math.max(0.05, (now - startMs) / 1000);
          this.fileTransfer = {
            id,
            name: file.name,
            totalBytes: file.size,
            sentBytes: offset,
            bytesPerSec: offset / elapsedSec,
            status: 'sending',
          };
          lastUiMs = now;
          this.onUpdate();
        }
      }

      if (abortState.cancelled) {
        finishedOnHost = true;
        return;
      }

      if (abortState.earlyAck) {
        finishedOnHost = true;
        const ack = abortState.earlyAck;
        this.finishFileTransferFromAck(id, file, ack);
        return;
      }

      if (dc.readyState !== 'open') {
        this.fileTransfer = {
          id,
          name: file.name,
          totalBytes: file.size,
          sentBytes: offset,
          bytesPerSec: 0,
          status: 'error',
          error: 'channel_closed',
        };
        this.scheduleFileDismiss(FILE_ERR_DISMISS_MS, id);
        this.onUpdate();
        return;
      }

      const ackPromise = new Promise<FileAckMessage>((resolve) => {
        if (abortState.earlyAck) {
          resolve(abortState.earlyAck);
          return;
        }
        const timer = window.setTimeout(() => {
          if (abortState.resolveAck) {
            abortState.resolveAck = undefined;
            resolve({ type: 'file_ack', id, ok: false, error: 'Timed out waiting for host.' });
          }
        }, FILE_ACK_TIMEOUT_MS);
        abortState.resolveAck = (ack) => {
          window.clearTimeout(timer);
          resolve(ack);
        };
      });

      dc.send(JSON.stringify({ type: 'file_end', id }));
      finishedOnHost = true;
      const ack = await ackPromise;
      if (abortState.cancelled) return;
      this.finishFileTransferFromAck(id, file, ack);
    } catch (err) {
      if (fileStartSent && !finishedOnHost && !abortState.cancelled && dc.readyState === 'open') {
        try {
          dc.send(JSON.stringify({ type: 'file_cancel', id }));
        } catch {
          // ignore secondary send errors while aborting
        }
      }
      if (abortState.cancelled) return;
      const msg = err instanceof Error ? err.message : String(err);
      this.fileTransfer = {
        id,
        name: file.name,
        totalBytes: file.size,
        sentBytes: this.fileTransfer?.sentBytes ?? 0,
        bytesPerSec: 0,
        status: 'error',
        error: msg,
      };
      this.log(`File transfer error: ${msg}`, true);
      this.scheduleFileDismiss(FILE_ERR_DISMISS_MS, id);
      this.onUpdate();
    } finally {
      if (this.activeFileAbort === abortState) {
        this.activeFileAbort = null;
      }
    }
  }

  private finishFileTransferFromAck(id: string, file: File, ack: FileAckMessage): void {
    if (ack.ok) {
      this.fileTransfer = {
        id,
        name: file.name,
        totalBytes: file.size,
        sentBytes: file.size,
        bytesPerSec: 0,
        status: 'done',
        savedPath: ack.saved_path,
      };
      this.log(`File saved on host: ${ack.saved_path || file.name}`);
      this.scheduleFileDismiss(FILE_DONE_DISMISS_MS, id);
    } else {
      this.fileTransfer = {
        id,
        name: file.name,
        totalBytes: file.size,
        sentBytes: this.fileTransfer?.sentBytes ?? 0,
        bytesPerSec: 0,
        status: 'error',
        error: ack.error || 'Transfer failed.',
      };
      this.log(`File transfer rejected: ${ack.error || 'unknown error'}`, true);
      this.scheduleFileDismiss(FILE_ERR_DISMISS_MS, id);
    }
    this.onUpdate();
  }

  private teardownPeer(sendDisconnectMsg: boolean): void {
    this.fileQueue = [];
    this.clearFileDismissTimer();
    if (this.activeFileAbort) {
      this.activeFileAbort.cancelled = true;
      if (this.activeFileAbort.resolveAck) {
        const resolve = this.activeFileAbort.resolveAck;
        this.activeFileAbort.resolveAck = undefined;
        resolve({
          type: 'file_ack',
          id: this.activeFileAbort.id,
          ok: false,
          error: 'channel_closed',
        });
      }
      this.activeFileAbort = null;
    }
    if (this.fileTransfer && this.fileTransfer.status === 'sending') {
      this.fileTransfer = null;
    }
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
