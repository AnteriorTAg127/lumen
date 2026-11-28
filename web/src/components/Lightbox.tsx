import { useCallback, useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ChevronLeft, ChevronRight, Maximize2, X } from 'lucide-react';

export type LightboxImage = { src: string; name?: string };

type LightboxProps = {
  images: LightboxImage[];
  index: number;
  onClose: () => void;
};

const MIN_ZOOM = 0.5;
const MAX_ZOOM = 4;

const clamp = (value: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, value));

/** 全屏灯箱：Esc 关闭、←/→ 切图、滚轮缩放 0.5–4x、双击复位。 */
export function Lightbox({ images, index, onClose }: LightboxProps) {
  const [current, setCurrent] = useState(() => Math.min(Math.max(index, 0), Math.max(images.length - 1, 0)));
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const stage = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; y: number; panX: number; panY: number } | null>(null);

  const go = useCallback((delta: number) => {
    setCurrent(value => {
      const next = value + delta;
      if (next < 0 || next >= images.length) return value;
      return next;
    });
  }, [images.length]);

  useEffect(() => {
    setZoom(1);
    setPan({ x: 0, y: 0 });
  }, [current]);

  useEffect(() => {
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    return () => {
      document.body.style.overflow = previousOverflow;
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopImmediatePropagation();
        onClose();
        return;
      }
      if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
        event.preventDefault();
        event.stopImmediatePropagation();
        go(event.key === 'ArrowLeft' ? -1 : 1);
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [go, onClose]);

  useEffect(() => {
    const element = stage.current;
    if (!element) return;
    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      const factor = event.deltaY > 0 ? 0.9 : 1.1;
      setZoom(value => {
        const next = clamp(value * factor);
        if (next <= 1) setPan({ x: 0, y: 0 });
        return next;
      });
    };
    element.addEventListener('wheel', onWheel, { passive: false });
    return () => element.removeEventListener('wheel', onWheel);
  }, []);

  const image = images[current];
  const total = images.length;

  if (!image || total === 0) return null;

  return createPortal(
    <div
      className="lightbox"
      role="dialog"
      aria-modal="true"
      aria-label="图片预览"
      onMouseDown={event => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="lightbox-bar">
        <span className="lightbox-counter">第 {current + 1} / {total} 张</span>
        <span className="lightbox-name" title={image.name}>{image.name}</span>
        <span className="lightbox-zoom">{Math.round(zoom * 100)}%</span>
        <button
          type="button"
          className="icon-button"
          title="复位（双击图片同样可用）"
          onClick={() => {
            setZoom(1);
            setPan({ x: 0, y: 0 });
          }}
        >
          <Maximize2 size={15} />
        </button>
        <button type="button" className="icon-button" title="关闭（Esc）" onClick={onClose}>
          <X size={16} />
        </button>
      </div>

      <div
        className="lightbox-stage"
        ref={stage}
        onDoubleClick={() => {
          setZoom(1);
          setPan({ x: 0, y: 0 });
        }}
        onMouseDown={event => {
          if (zoom <= 1) return;
          drag.current = { x: event.clientX, y: event.clientY, panX: pan.x, panY: pan.y };
        }}
        onMouseMove={event => {
          const start = drag.current;
          if (!start) return;
          setPan({ x: start.panX + (event.clientX - start.x), y: start.panY + (event.clientY - start.y) });
        }}
        onMouseUp={() => {
          drag.current = null;
        }}
        onMouseLeave={() => {
          drag.current = null;
        }}
      >
        <img
          src={image.src}
          alt={image.name ?? '图片'}
          className="lightbox-image"
          style={{ transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})` }}
          draggable={false}
        />
      </div>

      {total > 1 ? (
        <>
          <button
            type="button"
            className="lightbox-nav lightbox-prev"
            title="上一张（← 方向键）"
            disabled={current === 0}
            onClick={() => go(-1)}
          >
            <ChevronLeft size={22} />
          </button>
          <button
            type="button"
            className="lightbox-nav lightbox-next"
            title="下一张（→ 方向键）"
            disabled={current === total - 1}
            onClick={() => go(1)}
          >
            <ChevronRight size={22} />
          </button>
        </>
      ) : null}
      <div className="lightbox-hint">Esc 关闭 · 左右方向键切图 · 滚轮缩放 · 双击复位</div>
    </div>,
    document.body,
  );
}

export default Lightbox;