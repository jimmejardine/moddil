// The page's window: the canvas an image is shown on, the overlay, and the keyboard and mouse.

const KEYS = { KeyW: 1, KeyA: 2, KeyS: 4, KeyD: 8, KeyQ: 16, KeyE: 32 };

// The page's screen: the GPU's device, the canvas and what is made once and kept, the input
// since the last frame, and what the overlay shows.
export function newScreen() {
  const page = typeof document !== 'undefined';
  return {
    page,
    query: page ? new URLSearchParams(location.search) : null,
    device: undefined,
    format: null,
    canvas: null,
    context: null,
    overlay: null,
    pipelines: new Map(),
    blit: null,
    // The buffers of an image the CPU drew, and their bind groups (a set, as a launch's).
    buffers: {},
    groups: new Map(),
    // The launches in flight or not yet given up, by number, and the sets of buffers free.
    launches: new Map(),
    nextLaunch: 1,
    free: [],
    // How many launches are in flight, and the most there have been at once.
    flying: 0,
    most: 0,
    keys: 0,
    dx: 0,
    dy: 0,
    wheel: 0,
    last: null,
    frames: 0,
    fps: 0,
    gpuMs: null,
    size: '',
    dispatches: 0,
  };
}

// The canvas and the overlay, made (with the input's listeners) the first time they are needed.
export function canvasOf(screen) {
  if (screen.canvas) return screen.canvas;
  const c = document.createElement('canvas');
  c.id = 'screen';
  c.style.cssText = 'position:fixed;left:0;top:0;z-index:-1;background:#000';
  document.body.prepend(c);
  const o = document.createElement('div');
  o.id = 'stats';
  o.style.cssText =
    'position:fixed;right:8px;top:8px;padding:4px 8px;font:12px ui-monospace,monospace;' +
    'color:#e8eef8;background:rgba(0,0,0,.45);border-radius:4px;pointer-events:none';
  document.body.append(o);
  screen.overlay = o;
  addEventListener('keydown', (e) => {
    screen.keys |= KEYS[e.code] ?? 0;
  });
  addEventListener('keyup', (e) => {
    screen.keys &= ~(KEYS[e.code] ?? 0);
  });
  c.addEventListener('click', () => c.requestPointerLock?.());
  addEventListener('mousemove', (e) => {
    if (document.pointerLockElement !== c && !(e.buttons & 1)) return;
    screen.dx += e.movementX;
    screen.dy += e.movementY;
  });
  addEventListener('wheel', (e) => {
    screen.wheel += Math.sign(e.deltaY);
  });
  screen.canvas = c;
  return c;
}

// The window's size: the page's `?size=WxH`, or the window's in device pixels, so an image of
// that size is shown a pixel for each of the screen's (`fit`).
function windowSize(screen) {
  const m = /^(\d+)x(\d+)$/.exec(screen.query.get('size') ?? '');
  if (m) return [Number(m[1]), Number(m[2])];
  const r = devicePixelRatio || 1;
  return [Math.max(8, Math.round(innerWidth * r)), Math.max(8, Math.round(innerHeight * r))];
}

// Sizes canvas `c` for a `width` x `height` image, shown with no scaling: its CSS size is the
// image's in device pixels.
export function fit(c, width, height) {
  if (c.width !== width || c.height !== height) {
    c.width = width;
    c.height = height;
  }
  const r = devicePixelRatio || 1;
  const w = `${width / r}px`;
  const h = `${height / r}px`;
  if (c.style.width !== w) c.style.width = w;
  if (c.style.height !== h) c.style.height = h;
}

// The next animation frame's 8 words: the microseconds since the last frame, the window's
// size, the keys held, the mouse's and wheel's movement, and whether to stop.
export async function nextFrame(screen) {
  canvasOf(screen);
  const now = await new Promise((r) => requestAnimationFrame(r));
  const dt = screen.last === null ? 0 : Math.round((now - screen.last) * 1000);
  if (screen.last !== null && dt > 0) {
    const fps = 1e6 / dt;
    screen.fps = screen.fps ? screen.fps * 0.9 + fps * 0.1 : fps;
  }
  screen.last = now;
  screen.frames += 1;
  const gpu = screen.gpuMs === null ? '' : ` · gpu ${screen.gpuMs.toFixed(1)} ms`;
  screen.overlay.textContent = `${screen.fps.toFixed(0)} fps · ${screen.size}${gpu}`;
  const limit = Number(screen.query.get('frames') ?? 0);
  const [w, h] = windowSize(screen);
  const stop = limit > 0 && screen.frames > limit ? 1 : 0;
  const words = [dt, w, h, screen.keys, screen.dx, screen.dy, screen.wheel, stop];
  screen.dx = 0;
  screen.dy = 0;
  screen.wheel = 0;
  return words;
}
