import React, { useEffect, useRef, useState } from 'react';
import { StringKey } from '../i18n';
import { PairingQrPayload, decodeQrFromImageSource, parsePairingUri } from '../qr';

interface QrScannerModalProps {
  t: (key: StringKey) => string;
  onDecoded: (payload: PairingQrPayload) => void;
  onClose: () => void;
}

export const QrScannerModal: React.FC<QrScannerModalProps> = ({ t, onDecoded, onClose }) => {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const onDecodedRef = useRef(onDecoded);
  const onCloseRef = useRef(onClose);
  onDecodedRef.current = onDecoded;
  onCloseRef.current = onClose;

  const [cameraError, setCameraError] = useState<string>('');
  const [scanHint, setScanHint] = useState<string>('');
  const [starting, setStarting] = useState<boolean>(true);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onCloseRef.current();
      }
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, []);

  useEffect(() => {
    let cancelled = false;
    let stream: MediaStream | null = null;
    let rafId: number | null = null;
    let decoding = false;
    let lastScanAt = 0;

    const stopMedia = () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
      if (stream) {
        for (const track of stream.getTracks()) {
          track.stop();
        }
        stream = null;
      }
      if (videoRef.current) {
        videoRef.current.srcObject = null;
      }
    };

    const tick = (now: number) => {
      if (cancelled) return;
      rafId = requestAnimationFrame(tick);

      const video = videoRef.current;
      if (!video || decoding || now - lastScanAt < 140) return;
      if (video.readyState < 2 || video.videoWidth <= 0 || video.videoHeight <= 0) return;

      lastScanAt = now;
      decoding = true;
      void decodeQrFromImageSource(video)
        .then((raw) => {
          if (cancelled || !raw) return;
          const parsed = parsePairingUri(raw);
          if (parsed) {
            cancelled = true;
            stopMedia();
            onDecodedRef.current(parsed);
          } else {
            setScanHint(t('errQrInvalid'));
          }
        })
        .catch(() => {
          // Ignore transient frame decode errors while scanning
        })
        .finally(() => {
          decoding = false;
        });
    };

    const startCamera = async () => {
      if (
        typeof navigator === 'undefined' ||
        !navigator.mediaDevices ||
        typeof navigator.mediaDevices.getUserMedia !== 'function'
      ) {
        setStarting(false);
        setCameraError(t('errCameraUnavailable'));
        return;
      }

      try {
        stream = await navigator.mediaDevices.getUserMedia({
          video: { facingMode: 'environment' },
          audio: false,
        });
        if (cancelled) {
          stopMedia();
          return;
        }
        const video = videoRef.current;
        if (!video) {
          stopMedia();
          return;
        }
        video.srcObject = stream;
        await video.play().catch(() => {});
        if (cancelled) {
          stopMedia();
          return;
        }
        setStarting(false);
        rafId = requestAnimationFrame(tick);
      } catch {
        if (!cancelled) {
          setStarting(false);
          setCameraError(t('errCameraDenied'));
        }
        stopMedia();
      }
    };

    void startCamera();

    return () => {
      cancelled = true;
      stopMedia();
    };
  }, [t]);

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="qr-scan-modal-title"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="modal-card qr-scan-modal-card">
        <div className="modal-head">
          <div className="modal-head-text">
            <h2 id="qr-scan-modal-title" className="modal-title">
              {t('qrScanTitle')}
            </h2>
            <p className="modal-subtitle">{t('qrScanSubtitle')}</p>
          </div>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={onClose}
          >
            {t('close')}
          </button>
        </div>

        <div className="modal-body">
          {cameraError ? (
            <div className="notice error">{cameraError}</div>
          ) : (
            <div className="qr-video-frame">
              <video
                ref={videoRef}
                className="qr-video-preview"
                playsInline
                muted
                autoPlay
              />
              <div className="qr-scan-reticle" aria-hidden="true" />
              {starting && (
                <div className="qr-video-overlay">{t('qrScanStarting')}</div>
              )}
            </div>
          )}

          {scanHint && <div className="notice error">{scanHint}</div>}

          <div className="modal-actions">
            <button type="button" className="btn btn-secondary" onClick={onClose}>
              {t('cancel')}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
