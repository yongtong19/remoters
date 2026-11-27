// 48 kHz Stereo i16 PCM Web Audio Player
// Uses AudioWorklet on secure contexts (HTTPS / localhost) and falls back cleanly
// to ScriptProcessorNode on http:// LAN origins (Chrome, Edge, Firefox, Safari).

const WORKLET_SRC = `
class RemotersPcmProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.cap = 4096;
    this.ringL = new Float32Array(this.cap);
    this.ringR = new Float32Array(this.cap);
    this.r = 0;
    this.w = 0;
    this.len = 0;
    this.port.onmessage = (e) => {
      const msg = e.data;
      if (!msg || !msg.l || !msg.r) return;
      const l = msg.l;
      const r = msg.r;
      const n = l.length;
      if (this.len + n > this.cap) {
        const drop = Math.min(this.len, (this.len + n) - this.cap);
        this.r = (this.r + drop) % this.cap;
        this.len -= drop;
      }
      for (let i = 0; i < n; i++) {
        this.ringL[this.w] = l[i];
        this.ringR[this.w] = r[i];
        this.w = (this.w + 1) % this.cap;
      }
      this.len = Math.min(this.cap, this.len + n);
    };
  }
  process(_inputs, outputs) {
    const out = outputs[0];
    if (!out || out.length === 0) return true;
    const chL = out[0];
    const chR = out.length > 1 ? out[1] : null;
    const frames = chL.length;
    for (let i = 0; i < frames; i++) {
      if (this.len > 0) {
        chL[i] = this.ringL[this.r];
        if (chR) chR[i] = this.ringR[this.r];
        this.r = (this.r + 1) % this.cap;
        this.len--;
      } else {
        chL[i] = 0;
        if (chR) chR[i] = 0;
      }
    }
    return true;
  }
}
registerProcessor('remoters-pcm', RemotersPcmProcessor);
`;

export class PcmAudioPlayer {
  private ctx: AudioContext | null = null;
  private workletNode: AudioWorkletNode | null = null;
  private scriptNode: ScriptProcessorNode | null = null;
  private gainNode: GainNode | null = null;
  private initializing = false;
  private onStateChange?: () => void;

  public muted = false;
  public receivedAudio = false;
  public mode: 'idle' | 'worklet' | 'script' = 'idle';

  // Ring buffer for ScriptProcessorNode fallback (~85ms cap @ 48 kHz)
  private readonly capFrames = 4096;
  private readonly ringL = new Float32Array(4096);
  private readonly ringR = new Float32Array(4096);
  private readPos = 0;
  private writePos = 0;
  private bufferedFrames = 0;

  constructor(onStateChange?: () => void) {
    this.onStateChange = onStateChange;
  }

  public isSuspended(): boolean {
    return !this.ctx || this.ctx.state !== 'running';
  }

  public setMuted(muted: boolean): void {
    this.muted = muted;
    if (this.gainNode && this.ctx) {
      this.gainNode.gain.setValueAtTime(this.muted ? 0 : 1, this.ctx.currentTime);
    }
    if (this.muted) {
      this.readPos = 0;
      this.writePos = 0;
      this.bufferedFrames = 0;
    }
    this.onStateChange?.();
  }

  public async unlock(): Promise<void> {
    const AudioCtx =
      window.AudioContext ||
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!AudioCtx) return;

    if (!this.ctx) {
      try {
        this.ctx = new AudioCtx({ sampleRate: 48000, latencyHint: 'interactive' });
      } catch {
        this.ctx = new AudioCtx();
      }
      this.gainNode = this.ctx.createGain();
      this.gainNode.gain.value = this.muted ? 0 : 1;
      this.gainNode.connect(this.ctx.destination);
    }

    if (this.ctx.state === 'suspended') {
      try {
        await this.ctx.resume();
      } catch {
        // Autoplay policy may wait for next user gesture
      }
    }

    if (!this.workletNode && !this.scriptNode && !this.initializing) {
      this.initializing = true;
      await this.setupOutputNode();
      this.initializing = false;
    }
    this.onStateChange?.();
  }

  private async setupOutputNode(): Promise<void> {
    if (!this.ctx || !this.gainNode) return;
    if (
      window.isSecureContext &&
      this.ctx.audioWorklet &&
      typeof AudioWorkletNode !== 'undefined'
    ) {
      try {
        const blob = new Blob([WORKLET_SRC], { type: 'application/javascript' });
        const url = URL.createObjectURL(blob);
        try {
          await this.ctx.audioWorklet.addModule(url);
        } finally {
          URL.revokeObjectURL(url);
        }
        this.workletNode = new AudioWorkletNode(this.ctx, 'remoters-pcm', {
          numberOfInputs: 0,
          numberOfOutputs: 1,
          outputChannelCount: [2],
        });
        this.workletNode.connect(this.gainNode);
        this.mode = 'worklet';
        return;
      } catch {
        // Fall through cleanly to ScriptProcessorNode
      }
    }

    if (typeof this.ctx.createScriptProcessor === 'function') {
      const node = this.ctx.createScriptProcessor(1024, 0, 2);
      node.onaudioprocess = (ev) => {
        const outL = ev.outputBuffer.getChannelData(0);
        const outR = ev.outputBuffer.getChannelData(1);
        const n = outL.length;
        for (let i = 0; i < n; i++) {
          if (this.bufferedFrames > 0) {
            outL[i] = this.ringL[this.readPos];
            outR[i] = this.ringR[this.readPos];
            this.readPos = (this.readPos + 1) % this.capFrames;
            this.bufferedFrames--;
          } else {
            outL[i] = 0;
            outR[i] = 0;
          }
        }
      };
      node.connect(this.gainNode);
      this.scriptNode = node;
      this.mode = 'script';
    }
  }

  public pushPacket(arrayBuffer: ArrayBuffer): void {
    if (arrayBuffer.byteLength < 8) return;
    if (!this.receivedAudio) {
      this.receivedAudio = true;
      this.onStateChange?.();
    }
    if (this.muted || !this.ctx || this.ctx.state !== 'running') return;

    const dv = new DataView(arrayBuffer);
    const sampleRate = dv.getUint32(0, true) || 48000;
    const channels = Math.max(1, dv.getUint16(4, true) || 2);
    const pcmBytes = arrayBuffer.byteLength - 6;
    const sampleCount = Math.floor(pcmBytes / 2);
    const frames = Math.floor(sampleCount / channels);
    if (frames <= 0) return;

    const pcm = new Int16Array(arrayBuffer, 6, frames * channels);
    const targetRate = this.ctx.sampleRate || 48000;

    let outFrames = frames;
    let left: Float32Array;
    let right: Float32Array;

    if (sampleRate === targetRate) {
      left = new Float32Array(frames);
      right = new Float32Array(frames);
      if (channels === 1) {
        for (let i = 0; i < frames; i++) {
          const s = pcm[i] / 32768;
          left[i] = s;
          right[i] = s;
        }
      } else {
        for (let i = 0; i < frames; i++) {
          left[i] = pcm[i * channels] / 32768;
          right[i] = pcm[i * channels + 1] / 32768;
        }
      }
    } else {
      const ratio = sampleRate / targetRate;
      outFrames = Math.max(1, Math.round(frames / ratio));
      left = new Float32Array(outFrames);
      right = new Float32Array(outFrames);
      for (let i = 0; i < outFrames; i++) {
        const srcPos = i * ratio;
        const idx = Math.min(frames - 1, Math.floor(srcPos));
        const next = Math.min(frames - 1, idx + 1);
        const frac = srcPos - idx;
        const l0 = pcm[idx * channels] / 32768;
        const l1 = pcm[next * channels] / 32768;
        const r0 = channels > 1 ? pcm[idx * channels + 1] / 32768 : l0;
        const r1 = channels > 1 ? pcm[next * channels + 1] / 32768 : l1;
        left[i] = l0 + (l1 - l0) * frac;
        right[i] = r0 + (r1 - r0) * frac;
      }
    }

    if (this.mode === 'worklet' && this.workletNode) {
      this.workletNode.port.postMessage({ l: left, r: right }, [left.buffer, right.buffer]);
    } else if (this.mode === 'script' && this.scriptNode) {
      if (this.bufferedFrames + outFrames > this.capFrames) {
        const drop = Math.min(
          this.bufferedFrames,
          this.bufferedFrames + outFrames - this.capFrames
        );
        this.readPos = (this.readPos + drop) % this.capFrames;
        this.bufferedFrames -= drop;
      }
      for (let i = 0; i < outFrames; i++) {
        this.ringL[this.writePos] = left[i];
        this.ringR[this.writePos] = right[i];
        this.writePos = (this.writePos + 1) % this.capFrames;
      }
      this.bufferedFrames = Math.min(this.capFrames, this.bufferedFrames + outFrames);
    }
  }

  public close(): void {
    try {
      this.workletNode?.disconnect();
      this.scriptNode?.disconnect();
      this.gainNode?.disconnect();
      void this.ctx?.close();
    } catch {
      // ignore
    }
    this.workletNode = null;
    this.scriptNode = null;
    this.gainNode = null;
    this.ctx = null;
    this.mode = 'idle';
    this.bufferedFrames = 0;
  }
}
