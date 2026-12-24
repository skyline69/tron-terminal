export type ShaderMode = "dither" | "crt" | "bloom" | "raw";

export interface ShaderPreviewController {
  setMode: (mode: ShaderMode) => void;
  destroy: () => void;
}

/**
 * Exact 4x4 Bayer threshold table from examples/shaders/dither.wgsl.
 */
const BAYER_4X4: readonly number[] = [
  0, 8, 2, 10,
  12, 4, 14, 6,
  3, 11, 1, 9,
  15, 7, 13, 5,
];

const STAGE_WIDTH = 1040;
const STAGE_HEIGHT = 652;
const CROSSFADE_MS = 200;

interface StyledRun {
  readonly text: string;
  readonly color: string;
}

const TERM_BG = "#0a0e14";
const TERM_FG = "#d8e3ed";
const TERM_DIM = "#8796ab";
const TERM_CYAN = "#4fd6ff";
const TERM_GREEN = "#5ce6a6";
const TERM_YELLOW = "#ffe45c";
const TERM_MAGENTA = "#ff4fd8";
const TERM_PURPLE = "#c38bff";
const TERM_RED = "#ff5c75";

const TERMINAL_LINES: readonly (readonly StyledRun[])[] = [
  [
    { text: "│ ", color: TERM_GREEN },
    { text: "~/tron-terminal ", color: TERM_CYAN },
    { text: "main ", color: TERM_PURPLE },
    { text: "$ ", color: TERM_MAGENTA },
    { text: "cargo xtask bench e2e --cpus 0-7", color: TERM_FG },
  ],
  [
    { text: "  grid 100x30  median of 9 runs  Wayland / Ryzen 7 3700X", color: TERM_DIM },
  ],
  [{ text: "", color: TERM_FG }],
  [
    { text: "  workload                   ", color: TERM_DIM },
    { text: "tron    ", color: TERM_CYAN },
    { text: "alacritty  ", color: TERM_DIM },
    { text: "ghostty", color: TERM_DIM },
  ],
  [
    { text: "  launch to first command    ", color: TERM_FG },
    { text: " 57 ms  ", color: TERM_GREEN },
    { text: "  139 ms   ", color: TERM_FG },
    { text: " 385 ms", color: TERM_FG },
  ],
  [
    { text: "  unicode + cjk (31 MiB)     ", color: TERM_FG },
    { text: "334 ms  ", color: TERM_GREEN },
    { text: "  455 ms   ", color: TERM_FG },
    { text: " 379 ms", color: TERM_FG },
  ],
  [
    { text: "  true color sgr (44 MiB)    ", color: TERM_FG },
    { text: "572 ms  ", color: TERM_GREEN },
    { text: "  673 ms   ", color: TERM_FG },
    { text: "1157 ms", color: TERM_RED },
  ],
  [
    { text: "  plain ascii (54 MiB)       ", color: TERM_FG },
    { text: "692 ms  ", color: TERM_GREEN },
    { text: "  858 ms   ", color: TERM_FG },
    { text: " 730 ms", color: TERM_FG },
  ],
  [{ text: "", color: TERM_FG }],
  [
    { text: "│ ", color: TERM_GREEN },
    { text: "~/tron-terminal ", color: TERM_CYAN },
    { text: "$ ", color: TERM_MAGENTA },
    { text: "tron --version && kitty +kitten icat sun.png", color: TERM_FG },
  ],
  [
    { text: "  tron 0.5.4  wgpu / harfrust / 42 wgsl shaders", color: TERM_YELLOW },
  ],
];

function paintBaseTerminal(ctx: CanvasRenderingContext2D): void {
  ctx.fillStyle = TERM_BG;
  ctx.fillRect(0, 0, STAGE_WIDTH, STAGE_HEIGHT);

  const barGrad = ctx.createLinearGradient(0, 0, STAGE_WIDTH, 0);
  barGrad.addColorStop(0, "#0a0e14");
  barGrad.addColorStop(0.22, "#ff3d8b");
  barGrad.addColorStop(0.5, "#4fd6ff");
  barGrad.addColorStop(0.78, "#ffe45c");
  barGrad.addColorStop(1, "#0a0e14");
  ctx.fillStyle = barGrad;
  ctx.fillRect(0, 0, STAGE_WIDTH, 6);

  ctx.font = '500 22px "IBM Plex Mono", ui-monospace, monospace';
  ctx.textBaseline = "top";

  const startY = 30;
  const lineH = 34;

  for (let i = 0; i < TERMINAL_LINES.length; i++) {
    const line = TERMINAL_LINES[i];
    if (!line) {
      continue;
    }
    let cursorX = 28;
    const y = startY + i * lineH;
    for (const run of line) {
      ctx.fillStyle = run.color;
      ctx.fillText(run.text, cursorX, y);
      cursorX += ctx.measureText(run.text).width;
    }
  }

  const artX = 44;
  const artY = 424;
  const artW = STAGE_WIDTH - 88;
  const artH = 192;

  const skyGrad = ctx.createLinearGradient(artX, artY, artX, artY + artH * 0.72);
  skyGrad.addColorStop(0, "#0d0221");
  skyGrad.addColorStop(0.42, "#3a0c5c");
  skyGrad.addColorStop(0.78, "#a11c72");
  skyGrad.addColorStop(1, "#ff3d8b");
  ctx.fillStyle = skyGrad;
  ctx.fillRect(artX, artY, artW, artH * 0.72);

  const sunCx = artX + artW * 0.5;
  const horY = artY + Math.floor(artH * 0.72);
  const haloGrad = ctx.createRadialGradient(sunCx, horY - 12, 18, sunCx, horY - 12, 260);
  haloGrad.addColorStop(0, "rgba(255, 228, 92, 0.55)");
  haloGrad.addColorStop(0.45, "rgba(255, 61, 139, 0.32)");
  haloGrad.addColorStop(1, "rgba(13, 2, 33, 0)");
  ctx.fillStyle = haloGrad;
  ctx.fillRect(artX, artY, artW, horY - artY);

  // Striped Tron solar disk: clip stripes strictly to the circular disc above the horizon
  const sunR = 104;
  ctx.save();
  ctx.beginPath();
  ctx.rect(artX, artY, artW, horY - artY);
  ctx.clip();

  ctx.beginPath();
  ctx.arc(sunCx, horY + 6, sunR, 0, Math.PI * 2);
  ctx.clip();

  const sunGrad = ctx.createLinearGradient(sunCx, horY - sunR, sunCx, horY);
  sunGrad.addColorStop(0, "#ffe45c");
  sunGrad.addColorStop(0.55, "#ff7b6b");
  sunGrad.addColorStop(1, "#ff3d8b");
  ctx.fillStyle = sunGrad;
  ctx.fillRect(sunCx - sunR, horY - sunR, sunR * 2, sunR * 2);

  // Horizontal sun stripes clipped cleanly inside the sun disk
  ctx.fillStyle = "#3a0c5c";
  ctx.fillRect(sunCx - sunR, horY - 40, sunR * 2, 5);
  ctx.fillRect(sunCx - sunR, horY - 24, sunR * 2, 7);
  ctx.fillRect(sunCx - sunR, horY - 9, sunR * 2, 9);
  ctx.restore();

  // Perspective grid floor clipped strictly to the inline image bounds
  const floorH = artY + artH - horY;
  ctx.save();
  ctx.beginPath();
  ctx.rect(artX, horY, artW, floorH);
  ctx.clip();

  ctx.fillStyle = "#0d0221";
  ctx.fillRect(artX, horY, artW, floorH);

  const floorGlow = ctx.createLinearGradient(artX, horY, artX, artY + artH);
  floorGlow.addColorStop(0, "rgba(255, 79, 216, 0.28)");
  floorGlow.addColorStop(0.4, "rgba(79, 214, 255, 0.08)");
  floorGlow.addColorStop(1, "rgba(13, 2, 33, 0)");
  ctx.fillStyle = floorGlow;
  ctx.fillRect(artX, horY, artW, floorH);

  ctx.strokeStyle = "#4fd6ff";
  ctx.lineWidth = 2;
  ctx.beginPath();
  ctx.moveTo(artX, horY + 1);
  ctx.lineTo(artX + artW, horY + 1);
  ctx.moveTo(artX, horY + 12);
  ctx.lineTo(artX + artW, horY + 12);
  ctx.moveTo(artX, horY + 28);
  ctx.lineTo(artX + artW, horY + 28);
  ctx.moveTo(artX, horY + 48);
  ctx.lineTo(artX + artW, horY + 48);
  for (let k = -5; k <= 5; k++) {
    ctx.moveTo(sunCx + k * 48, horY);
    ctx.lineTo(sunCx + k * 145, artY + artH);
  }
  ctx.stroke();
  ctx.restore();
}

function renderDitherBuffer(
  src: Uint8ClampedArray,
  target: CanvasRenderingContext2D,
): void {
  const out = target.createImageData(STAGE_WIDTH, STAGE_HEIGHT);
  const dst = out.data;

  const levels = 3.0;
  const invLevels = 1.0 / levels;

  for (let y = 0; y < STAGE_HEIGHT; y++) {
    const by = ((y >> 1) & 3) << 2;
    for (let x = 0; x < STAGE_WIDTH; x++) {
      const idx = (y * STAGE_WIDTH + x) * 4;
      const r0 = (src[idx] ?? 0) / 255;
      const g0 = (src[idx + 1] ?? 0) / 255;
      const b0 = (src[idx + 2] ?? 0) / 255;

      const peak = Math.max(r0, g0, b0);
      if (peak < 0.085) {
        dst[idx] = 13;
        dst[idx + 1] = 2;
        dst[idx + 2] = 33;
        dst[idx + 3] = 255;
        continue;
      }

      const bayer = ((BAYER_4X4[by | ((x >> 1) & 3)] ?? 0) + 0.5) / 16.0 - 0.5;
      const spread = 0.72;

      const qr = Math.min(1, Math.max(0, Math.round(r0 * levels + bayer * spread) * invLevels));
      const qg = Math.min(1, Math.max(0, Math.round(g0 * levels + bayer * spread) * invLevels));
      const qb = Math.min(1, Math.max(0, Math.round(b0 * levels + bayer * spread) * invLevels));

      if (qr === 0 && qg === 0 && qb === 0) {
        dst[idx] = 13;
        dst[idx + 1] = 2;
        dst[idx + 2] = 33;
      } else {
        dst[idx] = Math.round(qr * 255);
        dst[idx + 1] = Math.round(qg * 255);
        dst[idx + 2] = Math.round(qb * 255);
      }
      dst[idx + 3] = 255;
    }
  }

  target.putImageData(out, 0, 0);
}

function renderCrtBuffer(
  src: Uint8ClampedArray,
  target: CanvasRenderingContext2D,
): void {
  const out = target.createImageData(STAGE_WIDTH, STAGE_HEIGHT);
  const dst = out.data;
  const halfW = STAGE_WIDTH * 0.5;
  const halfH = STAGE_HEIGHT * 0.5;

  for (let y = 0; y < STAGE_HEIGHT; y++) {
    const scanline = y % 3 === 0 ? 0.76 : 1.03;
    const dy = (y - halfH) / halfH;

    for (let x = 0; x < STAGE_WIDTH; x++) {
      const dx = (x - halfW) / halfW;
      const vignette = Math.max(0.62, 1.0 - (dx * dx + dy * dy) * 0.24);
      const factor = scanline * vignette;

      const rIdx = (y * STAGE_WIDTH + Math.min(STAGE_WIDTH - 1, x + 2)) * 4;
      const gIdx = (y * STAGE_WIDTH + x) * 4;
      const bIdx = (y * STAGE_WIDTH + Math.max(0, x - 2)) * 4;

      dst[gIdx] = Math.min(255, Math.round((src[rIdx] ?? 0) * factor * 1.05));
      dst[gIdx + 1] = Math.min(255, Math.round((src[gIdx + 1] ?? 0) * factor * 1.02));
      dst[gIdx + 2] = Math.min(255, Math.round((src[bIdx + 2] ?? 0) * factor * 1.09));
      dst[gIdx + 3] = 255;
    }
  }

  target.putImageData(out, 0, 0);
}

function renderBloomBuffer(
  sourceCanvas: HTMLCanvasElement,
  target: CanvasRenderingContext2D,
): void {
  target.clearRect(0, 0, STAGE_WIDTH, STAGE_HEIGHT);
  target.drawImage(sourceCanvas, 0, 0);

  target.save();
  target.globalCompositeOperation = "lighter";
  target.filter = "blur(8px) brightness(0.62) saturate(1.4)";
  target.drawImage(sourceCanvas, 0, 0);
  target.filter = "blur(20px) brightness(0.36) saturate(1.25)";
  target.drawImage(sourceCanvas, 0, 0);
  target.restore();
}

interface OffscreenBuffer {
  el: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D;
}

function createBuffer(willReadFrequently = false): OffscreenBuffer | null {
  const el = document.createElement("canvas");
  el.width = STAGE_WIDTH;
  el.height = STAGE_HEIGHT;
  const c = el.getContext("2d", { willReadFrequently });
  return c ? { el, ctx: c } : null;
}

export function mountShaderPreview(
  canvas: HTMLCanvasElement,
  initialMode: ShaderMode = "dither",
): ShaderPreviewController {
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    return {
      setMode: () => undefined,
      destroy: () => undefined,
    };
  }

  canvas.width = STAGE_WIDTH;
  canvas.height = STAGE_HEIGHT;

  const rawBuf = createBuffer(true);
  const ditherBuf = createBuffer(false);
  const crtBuf = createBuffer(false);
  const bloomBuf = createBuffer(false);
  const snapshotBuf = createBuffer(false);

  if (!rawBuf || !ditherBuf || !crtBuf || !bloomBuf || !snapshotBuf) {
    return {
      setMode: () => undefined,
      destroy: () => undefined,
    };
  }

  const cache: Record<ShaderMode, OffscreenBuffer> = {
    raw: rawBuf,
    dither: ditherBuf,
    crt: crtBuf,
    bloom: bloomBuf,
  };
  const snapshot: OffscreenBuffer = snapshotBuf;
  const targetCtx: CanvasRenderingContext2D = ctx;

  const reducedMotionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");
  let currentMode: ShaderMode = initialMode;
  let fadeRaf = 0;

  /**
   * Pre-bake all 4 shader outputs once so switching shaders blits on GPU in <0.2ms
   * with zero main-thread stutter, even under rapid clicking.
   */
  function bakeAllPasses(): void {
    paintBaseTerminal(cache.raw.ctx);
    const sourcePixels = cache.raw.ctx.getImageData(0, 0, STAGE_WIDTH, STAGE_HEIGHT).data;
    renderDitherBuffer(sourcePixels, cache.dither.ctx);
    renderCrtBuffer(sourcePixels, cache.crt.ctx);
    renderBloomBuffer(cache.raw.el, cache.bloom.ctx);
    targetCtx.drawImage(cache[currentMode].el, 0, 0);
  }

  function transitionTo(nextMode: ShaderMode): void {
    if (fadeRaf !== 0) {
      window.cancelAnimationFrame(fadeRaf);
      fadeRaf = 0;
    }

    // Snapshot whatever is currently displayed so rapid interrupts crossfade seamlessly
    snapshot.ctx.drawImage(canvas, 0, 0);
    currentMode = nextMode;
    const targetEl = cache[nextMode].el;

    if (reducedMotionQuery.matches) {
      targetCtx.globalAlpha = 1;
      targetCtx.drawImage(targetEl, 0, 0);
      return;
    }

    const startTime = performance.now();
    const step = (now: number): void => {
      const linear = Math.min(1, (now - startTime) / CROSSFADE_MS);
      const eased = 1 - Math.pow(1 - linear, 3);

      targetCtx.globalAlpha = 1;
      targetCtx.drawImage(snapshot.el, 0, 0);
      targetCtx.globalAlpha = eased;
      targetCtx.drawImage(targetEl, 0, 0);
      targetCtx.globalAlpha = 1;

      if (linear < 1) {
        fadeRaf = window.requestAnimationFrame(step);
      } else {
        fadeRaf = 0;
      }
    };

    fadeRaf = window.requestAnimationFrame(step);
  }

  bakeAllPasses();
  if ("fonts" in document) {
    void document.fonts.ready.then(() => {
      bakeAllPasses();
    });
  }

  return {
    setMode(mode: ShaderMode): void {
      if (mode === currentMode) {
        return;
      }
      transitionTo(mode);
    },
    destroy(): void {
      if (fadeRaf !== 0) {
        window.cancelAnimationFrame(fadeRaf);
        fadeRaf = 0;
      }
    },
  };
}
