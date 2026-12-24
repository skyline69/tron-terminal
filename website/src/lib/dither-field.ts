export interface DitherController {
  destroy: () => void;
}

/**
 * Exact 4x4 Bayer matrix matching examples/shaders/dither.wgsl.
 */
const BAYER_4X4: readonly number[] = [
  0, 8, 2, 10,
  12, 4, 14, 6,
  3, 11, 1, 9,
  15, 7, 13, 5,
];

/**
 * Discrete color buckets pulled directly from dist/dev.tron.Terminal.svg.
 */
const PALETTE: readonly string[] = [
  "#3a0c5c", // 0: deep sky violet
  "#6a4fd8", // 1: chrome indigo-violet
  "#ff3d8b", // 2: lower sky magenta
  "#ff4fd8", // 3: bezel & grid pink
  "#4fd6ff", // 4: bezel & shadow cyan
  "#8fe6ff", // 5: chrome sky ice
  "#ffe45c", // 6: solar gold crest
];

/**
 * Authentic terminal & Rust token streams flowing along orbital streamlines.
 */
const TOKEN_STREAM =
  "tron::wgpu::cells::harfrust::kitty::sixel::osc133::bayer4x4::metal::wayland::0x4fd6ff::0xff3d8b::0xffe45c::tla+::lean4::kani::loom::miri::57ms::500mib/s::";

const DENSITY_CHARS = " .,:;-=+*#%@";

const BG_COLOR = "#0d0221";
const TARGET_FRAME_MS = 1000 / 30;

function bayerThreshold(col: number, row: number): number {
  const index = ((row & 3) << 2) | (col & 3);
  const raw = BAYER_4X4[index] ?? 0;
  return (raw + 0.5) / 16;
}

function clamp01(value: number): number {
  if (value <= 0) {
    return 0;
  }
  if (value >= 1) {
    return 1;
  }
  return value;
}

function smoothstep(edge0: number, edge1: number, x: number): number {
  const t = clamp01((x - edge0) / (edge1 - edge0));
  return t * t * (3 - 2 * t);
}

interface ObstacleEllipse {
  cx: number;
  cy: number;
  rx: number;
  ry: number;
}

interface FieldSample {
  intensity: number;
  band: number;
  glyphOffset: number;
  pixelBlock: boolean;
}

function sampleWrappingVortex(
  px: number,
  py: number,
  width: number,
  height: number,
  time: number,
  ptrX: number,
  ptrY: number,
  obstacle: ObstacleEllipse | null,
): FieldSample {
  const aspect = width / height;
  const compact = aspect < 0.85;

  // Compute obstacle-relative elliptical coordinates so streamlines physically wrap around text
  let samplePx = px;
  let samplePy = py;
  let rimBoost = 0;
  let rimAngle = 0;
  let insideSoftening = 1;

  if (obstacle) {
    const ox = (px - obstacle.cx) / obstacle.rx;
    const oy = (py - obstacle.cy) / obstacle.ry;
    const rObs = Math.hypot(ox, oy);
    rimAngle = Math.atan2(oy, ox);

    // Potential-flow streamline deflection: bends orbital arms smoothly around the text envelope
    const invR2 = 1.0 / (rObs * rObs + 0.42);
    const deflect = Math.min(1.15, invR2) * 0.52;
    samplePx = px - ox * obstacle.rx * deflect;
    samplePy = py - oy * obstacle.ry * deflect;

    // Luminous tangential wake hugging the perimeter of the hero text cluster
    const rimDist = (rObs - 1.16) / 0.34;
    rimBoost = Math.exp(-(rimDist * rimDist));

    // Gently soften glyph density inside the feathered blur zone so foreground text leads clearly
    insideSoftening = 0.24 + 0.76 * smoothstep(0.5, 1.15, rObs);
  }

  const nx = samplePx / width;
  const ny = samplePy / height;

  // Anchor the swirling vortex center cleanly relative to the layout so arms sweep around text
  const cx = (compact ? 0.56 : 0.62) + (ptrX - 0.5) * 0.05;
  const cy = (compact ? 0.36 : 0.44) + (ptrY - 0.5) * 0.04;

  const dx = (nx - cx) * aspect;
  const dy = (ny - cy) * 1.42;
  const dist = Math.hypot(dx, dy);
  const angle = Math.atan2(dy, dx);

  // Differential orbital rotation: inner rings sweep faster than outer eddies
  const twist = angle + 3.85 / (dist + 0.3) - time * 0.44;
  const armPrimary = Math.sin(twist * 2.0 + dist * 5.0);
  const armSecondary = Math.cos(twist * 3.0 - dist * 8.6 + time * 0.28);
  const concentric = Math.sin(dist * 19.5 - time * 0.92 + Math.sin(angle * 2.0) * 1.25);

  const outerFade = Math.exp(-dist * dist * 1.15);
  const eyeHollow = 0.28 + 0.72 * smoothstep(0.05, 0.23, dist);
  const swirl = (armPrimary * 0.44 + armSecondary * 0.22 + concentric * 0.34) * 0.5 + 0.5;
  const ribbon = Math.pow(clamp01(swirl), 1.2);

  // Flowing wake currents tangentially orbiting the text boundary
  const wakeWave =
    Math.sin(rimAngle * 4.0 - time * 1.15 + dist * 6.0) * 0.5 + 0.5;
  const wakeStream = rimBoost * (0.36 + 0.58 * wakeWave);

  const baseIntensity = outerFade * eyeHollow * (0.28 + ribbon * 0.92);
  const intensity = clamp01((baseIntensity + wakeStream * 0.68) * insideSoftening);

  // Color progression from dist/dev.tron.Terminal.svg
  let band = 0;
  if (dist < 0.24 && ribbon > 0.54) {
    band = 6; // solar gold core
  } else if (wakeStream > 0.48 && wakeWave > 0.58) {
    band = wakeWave > 0.8 ? 5 : 4; // bright cyan/ice stream wrapping around text rim
  } else if (armPrimary > 0.2 && dist < 0.92) {
    band = ribbon > 0.68 ? 5 : 4; // chrome ice / electric cyan spiral arm
  } else if (concentric > 0.06 || wakeStream > 0.32) {
    band = ribbon > 0.58 ? 3 : 2; // bezel pink / hot magenta ridge
  } else {
    band = ribbon > 0.45 ? 1 : 0; // chrome violet / twilight violet outer mist
  }

  const glyphOffset = Math.floor(
    Math.abs(angle * 30 + dist * 64 + rimAngle * 14 * rimBoost - time * 15),
  );
  const pixelBlock = (ribbon > 0.79 && dist < 0.6) || (wakeStream > 0.72 && wakeWave > 0.85);

  return { intensity, band, glyphOffset, pixelBlock };
}

export function mountDitherField(
  canvas: HTMLCanvasElement,
  wrapTarget?: HTMLElement | null,
): DitherController {
  const context = canvas.getContext("2d", { alpha: false });
  if (!context) {
    return {
      destroy: () => undefined,
    };
  }

  const reducedMotionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");

  let paused = reducedMotionQuery.matches;
  let inViewport = true;
  let tabVisible = !document.hidden;
  let destroyed = false;
  let rafId = 0;
  let elapsedSeconds = 2.1;
  let lastTimestamp = 0;
  let lastDrawTimestamp = 0;

  let cssWidth = 0;
  let cssHeight = 0;
  let cellW = 9;
  let cellH = 13;
  let cols = 0;
  let rows = 0;
  let obstacle: ObstacleEllipse | null = null;

  let pointerTargetX = 0.6;
  let pointerTargetY = 0.42;
  let pointerX = 0.6;
  let pointerY = 0.42;

  const buckets: { x: number; y: number; ch: string; block: boolean }[][] = PALETTE.map(() => []);

  function measureObstacle(): void {
    if (!wrapTarget) {
      obstacle = null;
      return;
    }
    const cRect = canvas.getBoundingClientRect();
    const tRect = wrapTarget.getBoundingClientRect();
    if (tRect.width <= 0 || tRect.height <= 0) {
      obstacle = null;
      return;
    }
    obstacle = {
      cx: tRect.left - cRect.left + tRect.width * 0.48,
      cy: tRect.top - cRect.top + tRect.height * 0.5,
      rx: Math.max(120, tRect.width * 0.56),
      ry: Math.max(96, tRect.height * 0.58),
    };
  }

  function resize(): void {
    const rect = canvas.getBoundingClientRect();
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    cssWidth = Math.max(320, Math.round(rect.width));
    cssHeight = Math.max(320, Math.round(rect.height));

    canvas.width = Math.round(cssWidth * dpr);
    canvas.height = Math.round(cssHeight * dpr);
    context?.setTransform(dpr, 0, 0, dpr, 0, 0);

    const compact = cssWidth < 680;
    cellW = compact ? 8 : 9;
    cellH = compact ? 12 : 13;
    cols = Math.ceil(cssWidth / cellW);
    rows = Math.ceil(cssHeight / cellH);
    measureObstacle();
  }

  function renderFrame(): void {
    if (!context || cols === 0 || rows === 0) {
      return;
    }

    pointerX += (pointerTargetX - pointerX) * 0.08;
    pointerY += (pointerTargetY - pointerY) * 0.08;

    context.fillStyle = BG_COLOR;
    context.fillRect(0, 0, cssWidth, cssHeight);

    for (const bucket of buckets) {
      bucket.length = 0;
    }

    const tokenLen = TOKEN_STREAM.length;
    const densityLen = DENSITY_CHARS.length;

    for (let r = 0; r < rows; r++) {
      const py = (r + 0.5) * cellH;
      const ny = py / cssHeight;
      const bottomEdgeFade = 1 - smoothstep(0.84, 0.995, ny);
      const topEdgeFade = 0.2 + 0.8 * smoothstep(0.05, 0.16, ny);

      for (let c = 0; c < cols; c++) {
        const px = (c + 0.5) * cellW;

        const sample = sampleWrappingVortex(
          px,
          py,
          cssWidth,
          cssHeight,
          elapsedSeconds,
          pointerX,
          pointerY,
          obstacle,
        );

        const fieldValue = sample.intensity * bottomEdgeFade * topEdgeFade;
        const threshold = bayerThreshold(c, r);

        if (fieldValue <= threshold * 0.82) {
          continue;
        }

        const bucket = buckets[sample.band];
        if (!bucket) {
          continue;
        }

        let ch: string;
        if (fieldValue > 0.46) {
          const idx = (sample.glyphOffset + c + r * 7) % tokenLen;
          ch = TOKEN_STREAM.charAt(idx);
        } else {
          const dIdx = Math.min(
            densityLen - 1,
            Math.max(1, Math.floor(fieldValue * densityLen)),
          );
          ch = DENSITY_CHARS.charAt(dIdx);
        }

        bucket.push({
          x: c * cellW,
          y: r * cellH,
          ch,
          block: sample.pixelBlock && ((c + r) & 1) === 0,
        });
      }
    }

    context.font = `${cellH - 2}px "IBM Plex Mono", ui-monospace, monospace`;
    context.textBaseline = "top";
    // Keep background vortex atmospheric so foreground copy commands contrast
    context.globalAlpha = 0.8;

    for (let i = 0; i < PALETTE.length; i++) {
      const bucket = buckets[i];
      const color = PALETTE[i];
      if (!bucket || !color || bucket.length === 0) {
        continue;
      }

      context.fillStyle = color;
      for (const item of bucket) {
        if (item.block) {
          context.fillRect(item.x + 2, item.y + 4, 4, 4);
        } else {
          context.fillText(item.ch, item.x, item.y);
        }
      }
    }
    context.globalAlpha = 1;

    // Subtle crisp CRT scanlines inspired by dist/dev.tron.Terminal.svg
    context.fillStyle = "rgba(13, 2, 33, 0.18)";
    for (let y = 0; y < cssHeight; y += 4) {
      context.fillRect(0, y, cssWidth, 1);
    }
  }

  function shouldAnimate(): boolean {
    return !destroyed && !paused && inViewport && tabVisible;
  }

  function tick(timestamp: number): void {
    if (!shouldAnimate()) {
      rafId = 0;
      return;
    }

    if (lastTimestamp === 0) {
      lastTimestamp = timestamp;
    }

    const deltaMs = Math.min(100, timestamp - lastTimestamp);
    lastTimestamp = timestamp;

    if (timestamp - lastDrawTimestamp >= TARGET_FRAME_MS) {
      elapsedSeconds += deltaMs / 1000;
      lastDrawTimestamp = timestamp;
      renderFrame();
    }

    rafId = window.requestAnimationFrame(tick);
  }

  function syncLoop(): void {
    if (shouldAnimate()) {
      if (rafId === 0) {
        lastTimestamp = 0;
        rafId = window.requestAnimationFrame(tick);
      }
    } else if (rafId !== 0) {
      window.cancelAnimationFrame(rafId);
      rafId = 0;
    }
  }

  const handlePointerMove = (event: PointerEvent): void => {
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      return;
    }
    pointerTargetX = clamp01((event.clientX - rect.left) / rect.width);
    pointerTargetY = clamp01((event.clientY - rect.top) / rect.height);
  };

  const handleVisibilityChange = (): void => {
    tabVisible = !document.hidden;
    syncLoop();
  };

  const handleReducedMotionChange = (event: MediaQueryListEvent): void => {
    paused = event.matches;
    syncLoop();
    renderFrame();
  };

  const resizeObserver = new ResizeObserver(() => {
    resize();
    renderFrame();
  });

  const intersectionObserver = new IntersectionObserver(
    (entries) => {
      const entry = entries[0];
      if (!entry) {
        return;
      }
      inViewport = entry.isIntersecting;
      syncLoop();
    },
    { threshold: 0.02 },
  );

  resizeObserver.observe(canvas);
  if (wrapTarget) {
    resizeObserver.observe(wrapTarget);
  }
  intersectionObserver.observe(canvas);
  window.addEventListener("pointermove", handlePointerMove, { passive: true });
  document.addEventListener("visibilitychange", handleVisibilityChange);
  reducedMotionQuery.addEventListener("change", handleReducedMotionChange);

  resize();
  renderFrame();
  syncLoop();

  return {
    destroy(): void {
      destroyed = true;
      if (rafId !== 0) {
        window.cancelAnimationFrame(rafId);
        rafId = 0;
      }
      resizeObserver.disconnect();
      intersectionObserver.disconnect();
      window.removeEventListener("pointermove", handlePointerMove);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      reducedMotionQuery.removeEventListener("change", handleReducedMotionChange);
    },
  };
}
