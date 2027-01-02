// Generates the app tiles: `app/tern-icons/svg/tile-<name>.svg`, the full-color, Apple-style app
// icons Tern shows for what a pane runs (its Deck icon, `app/tern/src/view/deck.rs`) and
// beside every process in the task manager (`Program::icon`).
//
//   bun tools/icons/tiles.ts
//
// Every tile shares the body of Tern's own app icon (`app/tern/assets/icon`): a squircle with
// continuous corners filled top to bottom with its two colors and lit from above, its artwork
// lifted off the background by a soft shadow, and no outline but a faint rim. The shell keeps
// its original Tern mark. Art is drawn on a 64-unit square and scaled into the set's 16-unit grid.
// The files never paint with `currentColor`, so the icon set draws them in their own colors
// (`IconStyle::Color`). Tiles this script no longer makes are deleted.
import { readdirSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const ROOT = join(import.meta.dir, '..', '..');
const SVG = join(ROOT, 'app', 'tern-icons', 'svg');
const PREFIX = 'tile-';
/** The artboard's side, in art units. */
const SIZE = 64;
/** Corner radius and smoothing of the outline (Apple's app icon shape). */
const RADIUS = 14.4;
const SMOOTHING = 0.6;

/** One gradient stop color, or a pair for light and dark appearance. */
type StopColor = string | [light: string, dark: string];

/** One tile. */
type Tile = {
   /** Background colors, top to bottom (top left to bottom right with `diag`). */
   bg: [StopColor, StopColor];
   diag?: boolean;
   /** `<defs>` the art references (`#w` and `#bg` are always there). */
   defs?: string;
   /** Drawn flat on the background. */
   under?: string;
   /** Lifted off the background by the soft shadow. */
   art?: string;
   /** Drawn flat over the art. */
   over?: string;
   /** The shadow's color (black by default). */
   shade?: string;
};

const rad = (deg: number): number => (deg * Math.PI) / 180;
const n = (v: number): string => String(Math.round(v * 1000) / 1000);

/** The outline: a square with figma-squircle's smoothed corners. */
function squircle(size: number, radius: number, smoothing: number): string {
   const p = (1 + smoothing) * radius;
   const arcMeasure = 90 * (1 - smoothing);
   const arc = Math.sin(rad(arcMeasure / 2)) * radius * Math.SQRT2;
   const alpha = (90 - arcMeasure) / 2;
   const c = radius * Math.tan(rad(alpha / 2)) * Math.cos(rad(45 * smoothing));
   const d = c * Math.tan(rad(45 * smoothing));
   const b = (p - arc - c - d) / 3;
   const a = 2 * b;
   const r = n(radius);
   const [A, AB, ABC, BC, C, D, ARC] = [a, a + b, a + b + c, b + c, c, d, arc].map(n);
   const neg = (v: string | undefined): string => `-${v}`;
   return [
      `M${n(size - p)} 0`,
      `c${A} 0 ${AB} 0 ${ABC} ${D}a${r} ${r} 0 0 1 ${ARC} ${ARC}c${D} ${C} ${D} ${BC} ${D} ${ABC}`,
      `L${n(size)} ${n(size - p)}`,
      `c0 ${A} 0 ${AB} ${neg(D)} ${ABC}a${r} ${r} 0 0 1 ${neg(ARC)} ${ARC}c${neg(C)} ${D} ${neg(BC)} ${D} ${neg(ABC)} ${D}`,
      `L${n(p)} ${n(size)}`,
      `c${neg(A)} 0 ${neg(AB)} 0 ${neg(ABC)} ${neg(D)}a${r} ${r} 0 0 1 ${neg(ARC)} ${neg(ARC)}c${neg(D)} ${neg(C)} ${neg(D)} ${neg(BC)} ${neg(D)} ${neg(ABC)}`,
      `L0 ${n(p)}`,
      `c0 ${neg(A)} 0 ${neg(AB)} ${D} ${neg(ABC)}a${r} ${r} 0 0 1 ${ARC} ${neg(ARC)}c${C} ${neg(D)} ${BC} ${neg(D)} ${ABC} ${neg(D)}`,
      'Z',
   ].join('');
}

const SQUIRCLE = squircle(SIZE, RADIUS, SMOOTHING);

/** A linear gradient: `stops` as `[offset, color, opacity?]`, top to bottom unless `to` says. */
function linear(
   id: string,
   stops: [number, StopColor, number?][],
   to: { x1: number; y1: number; x2: number; y2: number; user?: boolean } = {
      x1: 0,
      y1: 0,
      x2: 0,
      y2: 1,
   },
): string {
   const units = to.user ? ' gradientUnits="userSpaceOnUse"' : '';
   const body = stops
      .map(([offset, color, opacity]) => {
         const alpha = opacity === undefined ? '' : ` stop-opacity="${opacity}"`;
         if (typeof color === 'string') {
            return `<stop offset="${offset}" stop-color="${color}"${alpha}/>`;
         }
         const [light, dark] = color;
         return `<stop offset="${offset}" stop-color="${dark}" style="stop-color:light-dark(${light},${dark})"${alpha}/>`;
      })
      .join('');
   return `<linearGradient id="${id}"${units} x1="${to.x1}" y1="${to.y1}" x2="${to.x2}" y2="${to.y2}">${body}</linearGradient>`;
}

/** A four-pointed sparkle centered on (`x`, `y`) reaching `r`, sides pinched to `q`. */
function sparkle(x: number, y: number, r: number, q = r * 0.16): string {
   return (
      `M${n(x)} ${n(y - r)}Q${n(x + q)} ${n(y - q)} ${n(x + r)} ${n(y)}` +
      `Q${n(x + q)} ${n(y + q)} ${n(x)} ${n(y + r)}Q${n(x - q)} ${n(y + q)} ${n(x - r)} ${n(y)}` +
      `Q${n(x - q)} ${n(y - q)} ${n(x)} ${n(y - r)}Z`
   );
}

/** A pointy-top hexagon centered on (`x`, `y`) with corners at radius `r`. */
function hexagon(x: number, y: number, r: number): string {
   const corners = Array.from({ length: 6 }, (_, i) => {
      const t = rad(-90 + 60 * i);
      return `${n(x + r * Math.cos(t))} ${n(y + r * Math.sin(t))}`;
   });
   return `M${corners.join('L')}Z`;
}

/** A regular polygon of `sides` centered on (`x`, `y`) with corners at radius `r`, one straight up. */
function polygon(x: number, y: number, r: number, sides: number): string {
   const corners = Array.from({ length: sides }, (_, i) => {
      const t = rad(-90 + (360 / sides) * i);
      return `${n(x + r * Math.cos(t))} ${n(y + r * Math.sin(t))}`;
   });
   return `M${corners.join('L')}Z`;
}

/** Rays from (`x`, `y`): one per length in `lengths`, evenly turned, the first straight up. */
function burst(x: number, y: number, from: number, lengths: number[]): string {
   return lengths
      .map((len, i) => {
         const t = rad(-90 + (360 / lengths.length) * i);
         const [c, s] = [Math.cos(t), Math.sin(t)];
         return `M${n(x + from * c)} ${n(y + from * s)}L${n(x + len * c)} ${n(y + len * s)}`;
      })
      .join('');
}

/** The paper the document tiles are printed on. */
const PAPER: [string, string] = ['#ffffff', '#e6e9ef'];
/** A page with its corner folded over, on the 64-unit board. */
const PAGE =
   'M21 12h15l10 10v27.5a3.5 3.5 0 0 1-3.5 3.5h-21.5a3.5 3.5 0 0 1-3.5-3.5v-34a3.5 3.5 0 0 1 3.5-3.5z';
const FOLD = 'M36 12v6.5a3.5 3.5 0 0 0 3.5 3.5H46z';
/** The blue snake of the Python mark; the yellow one is it turned half a turn. */
const SNAKE =
   'M24 12h12a6 6 0 0 1 6 6v9a5 5 0 0 1-5 5H27a6 6 0 0 0-6 6v7h-4a6 6 0 0 1-6-6v-7a6 6 0 0 1 6-6h14v-2H18v-6a6 6 0 0 1 6-6z';
/** Stroke attributes for round line art. */
const ROUND = 'fill="none" stroke-linecap="round" stroke-linejoin="round"';
/** omp's mark (`app-omp.svg`), on its 16-unit grid. */
const OMP = 'M1.45 2.55h13.1v2.18h-3.28v8.72H9.09V4.73H6.91v4.36H4.73V4.73H1.45z';

/** The Shell tile's original bird and horizon cursor, on the old 1024-unit app icon grid. */
const WING = 'M518 448C486 368 446 312 396 300C328 284 248 314 158 392C248 364 318 362 376 378C434 394 478 452 518 548Z';
const SHELL_MARK =
   `<g transform="scale(${n(SIZE / 824)}) translate(-100 -100)">` +
   '<g fill="url(#ink)" stroke="url(#ink)" stroke-width="40" stroke-linejoin="round">' +
   '<g transform="translate(482 442) scale(1) translate(-512 -512) rotate(-10 512 470)">' +
   `<path d="${WING}"/><path d="${WING}" transform="matrix(-1 0 0 1 1024 0)"/>` +
   '<path d="M512 452C536 452 548 486 546 520C544 556 530 584 512 596C494 584 480 556 478 520C476 486 488 452 512 452Z"/>' +
   '</g><rect x="384" y="704" width="320" height="64" rx="12" stroke-width="0"/></g></g>';

const TILES: Record<string, Tile> = {
   // ---- the shell and programs Tern doesn't know
   shell: {
      bg: [
         ['#fafafa', '#222222'],
         ['#dedede', '#070707'],
      ],
      defs:
         '<style>svg{color-scheme:light dark}</style>' +
         linear(
            'ink',
            [
               [0, ['#353535', '#ffffff']],
               [1, ['#1c1c1c', '#e4e4e4']],
            ],
            { x1: 0, y1: 250, x2: 0, y2: 700, user: true },
         ),
      art: SHELL_MARK,
   },
   exec: {
      bg: ['#a6acb5', '#5c626b'],
      art: '<rect x="13" y="16" width="38" height="32" rx="6.5" fill="url(#w)"/>',
      over:
         '<rect x="16.5" y="24" width="31" height="20.5" rx="3" fill="#25282e"/>' +
         '<circle cx="19.5" cy="20" r="1.6" fill="#ff5f57"/><circle cx="24.5" cy="20" r="1.6" fill="#febc2e"/>' +
         '<circle cx="29.5" cy="20" r="1.6" fill="#28c840"/>' +
         `<path d="m21.5 29.5 4.5 4-4.5 4M29 37.5h6" stroke="#6ef29a" stroke-width="2.4" ${ROUND}/>`,
   },
   // Terminal multiplexers: tmux's panes over its green status line.
   tmux: {
      bg: ['#3a3f47', '#111317'],
      art: '<rect x="11" y="13" width="42" height="38" rx="5" fill="#1c1f25"/>',
      over:
         '<path d="M32 16v24M33.5 28h16.5" stroke="#4d545f" stroke-width="1.6"/>' +
         `<path d="M15.5 20.5 19 23.5l-3.5 3M21 27h4" stroke="#8b939f" stroke-width="1.8" ${ROUND}/>` +
         '<path d="M11 42h42v4a5 5 0 0 1-5 5H16a5 5 0 0 1-5-5z" fill="#2fd463"/>' +
         '<rect x="14.5" y="44.5" width="6" height="3" rx="1" fill="#0d4a20"/>',
   },
   // ---- editors
   vim: {
      bg: ['#64d97f', '#0f8838'],
      under: '<path d="M32 7 57 32 32 57 7 32Z" fill="#fff" opacity=".14"/>',
      art: '<path d="M17 18h9.5L32 37l5.5-19H47L36.5 47h-9Z" fill="url(#w)" stroke="url(#w)" stroke-width="2" stroke-linejoin="round"/>',
      shade: '#05451a',
   },
   helix: {
      bg: ['#ad90ff', '#5332d4'],
      art:
         `<path d="M42 13c0 10-20 9-20 19s20 9 20 19" stroke="#cbbaff" stroke-width="5.5" ${ROUND}/>` +
         `<path d="M22 13c0 10 20 9 20 19s-20 9-20 19" stroke="url(#w)" stroke-width="5.5" ${ROUND}/>` +
         `<path d="M22 32c0 10 20 9 20 19" stroke="#cbbaff" stroke-width="5.5" ${ROUND}/>`,
      shade: '#24106e',
   },
   editor: {
      bg: PAPER,
      art:
         '<g transform="rotate(45 32 32)">' +
         '<path d="M26 13.5V11a3 3 0 0 1 3-3h6a3 3 0 0 1 3 3v2.5z" fill="#ff8ea4"/>' +
         '<rect x="26" y="13.5" width="12" height="4.5" fill="#c3c9d2"/>' +
         '<rect x="26" y="18" width="12" height="22" fill="#ffc83a"/>' +
         '<rect x="26" y="18" width="4" height="22" fill="#ffd96e"/>' +
         '<rect x="34" y="18" width="4" height="22" fill="#eea21b"/>' +
         '<path d="M26 40h12l-6 11z" fill="#f4d2a2"/><path d="M30.2 47.7 32 51l1.8-3.3z" fill="#3a3f47"/>' +
         '</g>',
   },
   emacs: {
      bg: ['#b48af5', '#5b2a9e'],
      art: '<circle cx="32" cy="32" r="19" fill="url(#w)"/>',
      over: `<path d="M41 19.5c-7-2-16-.5-16 3.5s13.5 1.5 13.5 5.5S22 32 22 37s12 5 19 2.5" stroke="#6a35b8" stroke-width="3.8" ${ROUND}/>`,
      shade: '#2e0f63',
   },
   // ---- monitors
   btop: {
      bg: ['#2e3449', '#0d1018'],
      defs: linear(
         'heat',
         [
            [0, '#ff5c6c'],
            [0.45, '#ffd23f'],
            [1, '#2fe08a'],
         ],
         { x1: 0, y1: 14, x2: 0, y2: 48, user: true },
      ),
      under: '<path d="M12 22.5h40M12 31.5h40M12 40.5h40" stroke="#fff" stroke-opacity=".07" stroke-width="1"/>',
      art:
         '<rect x="14" y="31" width="7.5" height="17" rx="2.2" fill="url(#heat)"/>' +
         '<rect x="22.8" y="19" width="7.5" height="29" rx="2.2" fill="url(#heat)"/>' +
         '<rect x="31.6" y="25" width="7.5" height="23" rx="2.2" fill="url(#heat)"/>' +
         '<rect x="40.4" y="14.5" width="7.5" height="33.5" rx="2.2" fill="url(#heat)"/>',
   },
   htop: {
      bg: ['#1f4441', '#071715'],
      under:
         '<rect x="12" y="17" width="40" height="7" rx="3.5" fill="#fff" opacity=".1"/>' +
         '<rect x="12" y="28.5" width="40" height="7" rx="3.5" fill="#fff" opacity=".1"/>' +
         '<rect x="12" y="40" width="40" height="7" rx="3.5" fill="#fff" opacity=".1"/>',
      art:
         '<rect x="12" y="17" width="28" height="7" rx="3.5" fill="#37e391"/>' +
         '<rect x="12" y="28.5" width="18" height="7" rx="3.5" fill="#4db4ff"/>' +
         '<rect x="12" y="40" width="33" height="7" rx="3.5" fill="#ff6b5e"/>',
   },
   top: {
      bg: ['#2c2e33', '#08090b'],
      under: '<path d="M21.5 8v48M32 8v48M42.5 8v48M8 21.5h48M8 32h48M8 42.5h48" stroke="#fff" stroke-opacity=".06" stroke-width="1"/>',
      art:
         `<path d="M10 34h10l4-8 6 16 5-24 5 19 3-6 3 3h8" stroke="#4ade80" stroke-opacity=".22" stroke-width="9" ${ROUND}/>` +
         `<path d="M10 34h10l4-8 6 16 5-24 5 19 3-6 3 3h8" stroke="#62f096" stroke-width="3.6" ${ROUND}/>`,
   },
   monitor: {
      bg: ['#62bbff', '#1c69e3'],
      art:
         `<path d="M17.3 43.5A16.5 16.5 0 1 1 46.7 43.5" stroke="url(#w)" stroke-width="5" ${ROUND}/>` +
         `<path d="M32 36 41.5 25.5" stroke="url(#w)" stroke-width="4.5" ${ROUND}/>` +
         '<circle cx="32" cy="36" r="4.8" fill="url(#w)"/>',
      over: '<circle cx="32" cy="36" r="1.9" fill="#2a74e8"/>',
      shade: '#0b3a8f',
   },
   // ---- git
   git: {
      bg: ['#ff8259', '#df3a1b'],
      art:
         `<path d="M24 22v20M24 38c0-9 16-7 16-16" stroke="url(#w)" stroke-width="4.5" ${ROUND}/>` +
         '<circle cx="24" cy="19" r="5.6" fill="url(#w)"/><circle cx="24" cy="45" r="5.6" fill="url(#w)"/>' +
         '<circle cx="40" cy="19" r="5.6" fill="url(#w)"/>',
      over:
         '<circle cx="24" cy="19" r="2.3" fill="#f86a43"/><circle cx="24" cy="45" r="2.3" fill="#ea4d2b"/>' +
         '<circle cx="40" cy="19" r="2.3" fill="#f86a43"/>',
      shade: '#7a1a05',
   },
   // A GitHub block: a pull request's branch merging back, on GitHub's ink.
   github: {
      bg: ['#3d444d', '#0d1117'],
      art:
         `<path d="M19 24.5v27M34.5 19h6.5a4.5 4.5 0 0 1 4.5 4.5v16" stroke="url(#w)" stroke-width="4.5" ${ROUND}/>` +
         '<circle cx="19" cy="19" r="5.6" fill="url(#w)"/><circle cx="45.5" cy="45" r="5.6" fill="url(#w)"/>',
      over: '<circle cx="19" cy="19" r="2.3" fill="#363c44"/><circle cx="45.5" cy="45" r="2.3" fill="#1a1f26"/>',
      shade: '#000000',
   },
   lazygit: {
      bg: ['#ffdb6a', '#f2a00d'],
      art:
         `<path d="M24 16v30M40 21c0 10-16 8-16 17" stroke="#3b2805" stroke-width="4.5" ${ROUND}/>` +
         '<circle cx="24" cy="46" r="5.6" fill="#3b2805"/><circle cx="40" cy="18" r="5.6" fill="#3b2805"/>',
      over: '<circle cx="24" cy="46" r="2.3" fill="#f6b52b"/><circle cx="40" cy="18" r="2.3" fill="#ffd45a"/>',
      shade: '#8a5200',
   },
   // ---- agents
   claude: {
      bg: ['#f09d77', '#c65a32'],
      art: `<path d="${burst(32, 32, 2.5, [17, 12.5, 16, 13, 17, 12.5, 16.5, 13, 17, 12.5, 16, 13])}" stroke="#fff6ef" stroke-width="4.6" ${ROUND}/>`,
      shade: '#6b2108',
   },
   codex: {
      bg: ['#ffffff', '#e0e2e8'],
      art:
         `<circle cx="26" cy="32" r="10" stroke="#17181c" stroke-width="5" ${ROUND}/>` +
         `<circle cx="38" cy="32" r="10" stroke="#17181c" stroke-width="5" ${ROUND}/>`,
      over:
         '<path d="M28.59 22.34A10 10 0 0 1 34.66 27" fill="none" stroke="#f3f4f6" stroke-width="9"/>' +
         '<path d="M28.59 22.34A10 10 0 0 1 34.66 27" fill="none" stroke="#17181c" stroke-width="5"/>',
   },
   omp: {
      bg: ['#4ad4ff', '#3a62ff'],
      diag: true,
      art:
         `<g transform="translate(32 33) scale(2.5) translate(-8 -8)"><path d="${OMP}" fill="#fff"/>` +
         '<rect x="4.73" y="9.09" width="2.18" height="2.18" fill="#fff" opacity=".55"/></g>',
      shade: '#0b2a9a',
   },
   hermes: {
      bg: ['#ffdb70', '#e09f10'],
      art:
         `<path d="M32 19v31" stroke="#1b1b33" stroke-width="4" ${ROUND}/>` +
         '<circle cx="32" cy="15.5" r="4" fill="#1b1b33"/>' +
         '<path d="M30 22.5c-4-5-11-7-18-5 3 5 10 8 18 7zM34 22.5c4-5 11-7 18-5-3 5-10 8-18 7z" fill="#1b1b33"/>' +
         `<path d="M38.5 28c0 4.5-13 4-13 9s13 4.5 13 9M25.5 28c0 4.5 13 4 13 9s-13 4.5-13 9" stroke="#1b1b33" stroke-width="3.2" ${ROUND}/>`,
      shade: '#7a4d00',
   },
   agent: {
      bg: ['#2d2750', '#0b0916'],
      defs: linear(
         'spark',
         [
            [0, '#ff8fd0'],
            [0.5, '#b18cff'],
            [1, '#62b0ff'],
         ],
         { x1: 14, y1: 14, x2: 50, y2: 50, user: true },
      ),
      art: `<path d="${sparkle(29, 35, 16)}${sparkle(45, 19, 7.5)}" fill="url(#spark)"/>`,
   },
   gemini: {
      bg: ['#ffffff', '#e6eaf4'],
      defs: linear(
         'gem',
         [
            [0, '#4f8cff'],
            [0.55, '#7b6cf6'],
            [1, '#d46be0'],
         ],
         { x1: 14, y1: 14, x2: 50, y2: 50, user: true },
      ),
      art: `<path d="${sparkle(32, 32, 20, 2.4)}" fill="url(#gem)"/>`,
   },
   copilot: {
      bg: ['#3d4148', '#0f1114'],
      art: '<path d="M13 31c0-10 7-15 19-15s19 5 19 15v8c0 6.5-8.5 10.5-19 10.5S13 45.5 13 39z" fill="url(#w)"/>',
      over:
         '<rect x="17.5" y="23" width="13" height="9.5" rx="4.75" fill="#1d2027"/>' +
         '<rect x="33.5" y="23" width="13" height="9.5" rx="4.75" fill="#1d2027"/>' +
         '<rect x="26.2" y="37.5" width="3" height="5.5" rx="1.5" fill="#1d2027"/>' +
         '<rect x="34.8" y="37.5" width="3" height="5.5" rx="1.5" fill="#1d2027"/>',
   },
   'cursor-agent': {
      bg: ['#2e2e30', '#09090a'],
      art:
         '<path d="M32 14.5 47.5 23.5 32 32.5 16.5 23.5z" fill="#f4f4f5"/>' +
         '<path d="M16.5 23.5 32 32.5v18L16.5 41.5z" fill="#8e8e93"/>' +
         '<path d="M32 32.5 47.5 23.5v18L32 50.5z" fill="#c7c7cc"/>',
   },
   opencode: {
      bg: ['#2c2c31', '#0a0a0c'],
      art: '<path d="M16 12h32v40H16z" fill="url(#w)"/>',
      over: '<rect x="24" y="20" width="16" height="24" fill="#34343a"/>',
   },
   carly: {
      bg: ['#ff5aa0', '#7559ff'],
      diag: true,
      defs: linear(
         'cg',
         [
            [0, '#ff4f9a'],
            [1, '#7b5cff'],
         ],
         { x1: 22, y1: 20, x2: 42, y2: 36, user: true },
      ),
      art: '<path d="M25 15h14a11 11 0 0 1 11 11v4a11 11 0 0 1-11 11h-9.5l-8.5 7.5v-8.3A11 11 0 0 1 14 30v-4a11 11 0 0 1 11-11z" fill="url(#w)"/>',
      over: `<path d="${sparkle(32, 28, 8.5)}" fill="url(#cg)"/>`,
      shade: '#4a1180',
   },
   // ---- languages and runtimes
   // Rust as Ferris, its crab.
   cargo: {
      bg: ['#fff3e6', '#f5d3b0'],
      defs: linear('shell', [
         [0, '#ff7b33'],
         [1, '#e2420a'],
      ]),
      art:
         `<path d="M17.5 37 14 27.5M46.5 37 50 27.5M20 45.5l-3.5 4.5M25.5 46.5 24 51M38.5 46.5 40 51M44 45.5l3.5 4.5" stroke="#e8480e" stroke-width="3.2" ${ROUND}/>` +
         '<path d="M13 22.5a5.6 5.6 0 1 0 5.2 7.7l-4.6-1.9 3.6-3.5a5.6 5.6 0 0 0-4.2-2.3zM51 22.5a5.6 5.6 0 1 1-5.2 7.7l4.6-1.9-3.6-3.5a5.6 5.6 0 0 1 4.2-2.3z" fill="url(#shell)"/>' +
         '<path d="M13.5 41c0-10.5 8.3-18 18.5-18s18.5 7.5 18.5 18c0 3-2.2 5-5.2 5H18.7c-3 0-5.2-2-5.2-5z" fill="url(#shell)"/>',
      over:
         '<circle cx="26.5" cy="34" r="3.3" fill="#1c1210"/><circle cx="37.5" cy="34" r="3.3" fill="#1c1210"/>' +
         '<circle cx="27.6" cy="32.9" r="1.1" fill="#fff"/><circle cx="38.6" cy="32.9" r="1.1" fill="#fff"/>' +
         `<path d="M29.8 39.8c1.4 1.3 3 1.3 4.4 0" stroke="#1c1210" stroke-width="1.7" ${ROUND}/>`,
      shade: '#7a3000',
   },
   node: {
      bg: ['#74d05a', '#2b7a30'],
      art: `<path d="${hexagon(32, 32, 18)}" fill="url(#w)" stroke="url(#w)" stroke-width="3" stroke-linejoin="round"/>`,
      over: `<path d="${hexagon(32, 32, 9)}" fill="#45a242" stroke="#45a242" stroke-width="2" stroke-linejoin="round"/>`,
      shade: '#0f3d12',
   },
   bun: {
      bg: ['#fff8ec', '#f3d9b0'],
      art: '<path d="M12.5 36c0-10 8.7-17.5 19.5-17.5S51.5 26 51.5 36c0 6.8-8.7 11-19.5 11s-19.5-4.2-19.5-11z" fill="#fbe0b0" stroke="#3a2614" stroke-width="2.6"/>',
      over:
         `<path d="M21.5 26c3-2.6 6.4-3.7 10.5-3.7" stroke="#fff" stroke-opacity=".8" stroke-width="2.4" ${ROUND}/>` +
         '<ellipse cx="26" cy="35" rx="2" ry="2.6" fill="#2a1a0c"/><ellipse cx="38" cy="35" rx="2" ry="2.6" fill="#2a1a0c"/>' +
         `<path d="M29.6 39.2c1.4 1.6 3.4 1.6 4.8 0" stroke="#2a1a0c" stroke-width="1.9" ${ROUND}/>` +
         '<ellipse cx="20.5" cy="39" rx="3.4" ry="2" fill="#ff9db0" opacity=".85"/>' +
         '<ellipse cx="43.5" cy="39" rx="3.4" ry="2" fill="#ff9db0" opacity=".85"/>',
      shade: '#7a4a10',
   },
   deno: {
      bg: ['#404047', '#0e0e11'],
      defs: '<clipPath id="disc"><circle cx="32" cy="32" r="17.5"/></clipPath>',
      art: '<circle cx="32" cy="32" r="17.5" fill="url(#w)"/>',
      over:
         '<path clip-path="url(#disc)" d="M21 54C21 41 25.5 30 31 24.5c2.5-3.8 8.6-6 12.2-2.9 2.4 2 1.6 5.2-1.2 5.6-3.4.5-6.4.8-8.2 3.4C31.2 35.5 31 44 34 54z" fill="#111114"/>' +
         '<circle cx="38.6" cy="22.6" r="1.5" fill="#fff"/>' +
         `<path d="M45 33.5l-2 3.5M48.5 38.5l-2 3.5M43.5 43l-2 3.5" stroke="#9a9aa3" stroke-width="1.6" ${ROUND}/>`,
   },
   python: {
      bg: ['#ffffff', '#e5ebf3'],
      defs:
         linear('blue', [
            [0, '#5a9be0'],
            [1, '#2c62ab'],
         ]) +
         linear('yellow', [
            [0, '#f5bd2c'],
            [1, '#ffe35c'],
         ]),
      art:
         '<g transform="translate(32 32) scale(.84) translate(-32 -32)">' +
         `<path d="${SNAKE}" fill="url(#blue)"/>` +
         `<path d="${SNAKE}" transform="rotate(180 32 32)" fill="url(#yellow)" stroke="#f4f7fb" stroke-width="1.6"/>` +
         '<circle cx="24.5" cy="17.5" r="2" fill="#fff"/><circle cx="39.5" cy="46.5" r="2" fill="#fff"/></g>',
   },
   ruby: {
      bg: ['#fff6f6', '#f3dcdc'],
      art:
         '<path d="M22 18h20l10 10-20 22-20-22z" fill="#c41922"/>' +
         '<path d="M22 18 12 28h15z" fill="#ff8a8e"/><path d="M22 18h10l-5 10z" fill="#ffb3b5"/>' +
         '<path d="M32 18l-5 10h10z" fill="#ff6b71"/><path d="M32 18h10l-5 10z" fill="#ff9da0"/>' +
         '<path d="M42 18l10 10H37z" fill="#ff5c63"/>' +
         '<path d="M12 28h15l5 22z" fill="#e8343c"/><path d="M27 28h10l-5 22z" fill="#c41922"/>' +
         '<path d="M37 28h15L32 50z" fill="#99121a"/>',
      shade: '#7a0a10',
   },
   java: {
      bg: ['#fffaf3', '#f1e0c8'],
      defs: linear('cup', [
         [0, '#4f93e4'],
         [1, '#2558a6'],
      ]),
      art:
         '<g transform="translate(-2.5 -1)">' +
         '<path d="M17 31h26v6a11 11 0 0 1-11 11h-4a11 11 0 0 1-11-11z" fill="url(#cup)"/>' +
         '<path d="M43 33.5h2.5a4.75 4.75 0 0 1 0 9.5H42" fill="none" stroke="#2f69b8" stroke-width="3.6"/>' +
         `<path d="M15 52.5h30" stroke="#2f69b8" stroke-width="3.6" ${ROUND}/>` +
         `<path d="M26.5 13c-3.5 4 3.5 6.5 0 11.5M34.5 15c-3.5 4 3.5 6.5 0 11.5" stroke="#f0652e" stroke-width="3.4" ${ROUND}/>` +
         '</g>',
   },
   go: {
      bg: ['#72e1ff', '#079dd6'],
      art:
         '<rect x="29.2" y="44.2" width="5.6" height="5.4" rx="1" fill="#fff"/>' +
         '<ellipse cx="32" cy="41" rx="8" ry="5.6" fill="#f3d5b5"/>' +
         '<circle cx="22.5" cy="27" r="8.5" fill="#fff"/><circle cx="41.5" cy="27" r="8.5" fill="#fff"/>',
      over:
         '<path d="M32 46.6v3" stroke="#cfd6de" stroke-width=".8"/>' +
         '<ellipse cx="32" cy="37.2" rx="3.6" ry="2.4" fill="#2b1d16"/>' +
         '<circle cx="25" cy="28.5" r="3.6" fill="#1d1d22"/><circle cx="44" cy="28.5" r="3.6" fill="#1d1d22"/>' +
         '<circle cx="26.2" cy="27.2" r="1.1" fill="#fff"/><circle cx="45.2" cy="27.2" r="1.1" fill="#fff"/>',
      shade: '#004f73',
   },
   docker: {
      bg: ['#40adff', '#0a5bd3'],
      art:
         '<path d="M15.5 28.5h6v5.5h-6zM22.5 28.5h6v5.5h-6zM29.5 28.5h6v5.5h-6zM36.5 28.5h6v5.5h-6zM22.5 22h6v5.5h-6zM29.5 22h6v5.5h-6zM29.5 15.5h6v5.5h-6z" fill="url(#w)"/>' +
         '<path d="M10 35.5h42.5c1.6-2.2 3.4-2.8 5.3-2.4-.4 2.4-1.8 3.8-3.6 4.4C51.5 46 42.5 52 30 52 18.5 52 11.6 45 10 35.5z" fill="url(#w)"/>',
      over: '<circle cx="20" cy="41.5" r="1.8" fill="#1569dc"/>',
      shade: '#00327a',
   },
   kubernetes: {
      bg: ['#5f93f5', '#2155cc'],
      art: `<path d="${polygon(32, 32, 20, 7)}" fill="url(#w)" stroke="url(#w)" stroke-width="3" stroke-linejoin="round"/>`,
      over:
         '<circle cx="32" cy="32" r="11" fill="none" stroke="#326ce5" stroke-width="3"/>' +
         `<path d="${burst(32, 32, 3.5, [15.5, 15.5, 15.5, 15.5, 15.5, 15.5, 15.5])}" stroke="#326ce5" stroke-width="2.6" ${ROUND}/>` +
         '<circle cx="32" cy="32" r="3.4" fill="#326ce5"/>',
      shade: '#0b2c80',
   },
   terraform: {
      bg: ['#a57af0', '#5a2ea6'],
      art:
         '<path d="M14 11 25 17.5V30L14 23.5z" fill="url(#w)"/><path d="M28 19.5 39 26V38.5L28 32z" fill="url(#w)"/>' +
         '<path d="M28 35.5 39 42V54.5L28 48z" fill="url(#w)"/><path d="M42 26 53 19.5V32L42 38.5z" fill="#d9c7fa"/>',
      shade: '#2b0d66',
   },
   nix: {
      bg: ['#8cc6ff', '#3f74d6'],
      under: `<g transform="rotate(30 32 32)"><path d="${burst(32, 32, 7, [14, 14, 14, 14, 14, 14])}" stroke="#fff" stroke-opacity=".35" stroke-width="5" ${ROUND}/></g>`,
      art: `<path d="${burst(32, 32, 6, [19, 19, 19, 19, 19, 19])}" stroke="url(#w)" stroke-width="6.5" ${ROUND}/>`,
      shade: '#173f8a',
   },
   // Package managers (brew, apt, pacman…): a parcel.
   packages: {
      bg: ['#ffd27f', '#e8901a'],
      art:
         '<path d="M32 13 50 22 32 31 14 22z" fill="#fff4de"/>' +
         '<path d="M14 22 32 31v22L14 44z" fill="#fbe2b6"/><path d="M32 31 50 22v22L32 53z" fill="#efc98a"/>',
      over: '<path d="M23 17.5 41 26.5v7" fill="none" stroke="#d48f2f" stroke-width="3"/>',
      shade: '#8a4a00',
   },
   lua: {
      bg: ['#4252d6', '#00007a'],
      art: '<circle cx="30" cy="34" r="17" fill="url(#w)"/><circle cx="48.5" cy="15.5" r="5" fill="url(#w)"/>',
      over: '<circle cx="36" cy="28" r="5" fill="#1b2ab0"/>',
      shade: '#000033',
   },
   php: {
      bg: ['#a3a7e0', '#5459a3'],
      art: '<ellipse cx="32" cy="32" rx="21" ry="13" fill="url(#w)"/>',
      over: `<path d="M19 28v12M19 28h3.5a3 3 0 0 1 0 6H19M28 25v11M28 30.5c0-2.6 4.5-2.6 4.5 0V36M37 28v12M37 28h3.5a3 3 0 0 1 0 6H37" stroke="#4f5398" stroke-width="2.4" ${ROUND}/>`,
      shade: '#23265e',
   },
   elixir: {
      bg: ['#a77ad6', '#4b2672'],
      art: '<path d="M32 11c-6 9-15 19-15 29a15 15 0 0 0 30 0c0-10-9-20-15-29z" fill="url(#w)"/>',
      over: `<path d="M27 34c-2 3-3 6-2 9" stroke="#c9b0e6" stroke-width="2.6" ${ROUND}/>`,
      shade: '#230a40',
   },
   haskell: {
      bg: ['#9475d6', '#3f3470'],
      art:
         '<path d="M12 16h7l9 16-9 16h-7l9-16z" fill="#d8ccf4"/>' +
         '<path d="M23 16h7l20 32h-7l-6.25-10L30.5 48h-7l10-16z" fill="url(#w)"/>' +
         '<path d="M42 25.5h10v5h-7zM46.5 33.5h5.5v5h-2.5z" fill="#d8ccf4"/>',
      shade: '#1c1440',
   },
   swift: {
      bg: ['#ff9a52', '#f0442e'],
      art: '<path d="M45 44c3-6 1-15-8-23 3 5 3.5 10 1.5 13C33 30 24 23 17 17c5 6 11 12 13 15-6-3-13-8-15-10 6 9 14 17 23 21-5 2-12 2-20-2 6 6 15 9 22 7 4-1 7 0 9 2 0-2-1-4-4-6z" fill="url(#w)"/>',
      shade: '#801500',
   },
   zig: {
      bg: ['#ffc458', '#ee8a00'],
      art: '<path d="M16 17h32L28 41h20v6H16l20-24H16z" fill="url(#w)" stroke="url(#w)" stroke-width="2" stroke-linejoin="round"/>',
      shade: '#7a4100',
   },
   julia: {
      bg: PAPER,
      art:
         '<circle cx="32" cy="21" r="9" fill="#389826"/><circle cx="21" cy="40" r="9" fill="#cb3c33"/>' +
         '<circle cx="43" cy="40" r="9" fill="#9558b2"/>',
   },
   // ---- builds
   make: {
      bg: ['#97a3b5', '#4a5567'],
      defs: linear('steel', [
         [0, '#ffffff'],
         [1, '#b4bcc8'],
      ]),
      art:
         `<path d="M19.5 48.5 36 32" stroke="#c98a4b" stroke-width="6" ${ROUND}/>` +
         '<rect x="28.5" y="22.5" width="24" height="10" rx="2.5" transform="rotate(45 40.5 27.5)" fill="url(#steel)"/>',
      shade: '#1d2430',
   },
   build: {
      bg: ['#ffc15a', '#ec730f'],
      art: '<path d="M36 11 18.5 35.5H31L27.5 53 45.5 27.5H33.5z" fill="url(#w)" stroke="url(#w)" stroke-width="2.4" stroke-linejoin="round"/>',
      shade: '#8f3f00',
   },
   // ---- remote, pagers and databases
   ssh: {
      bg: ['#435079', '#12172b'],
      defs: linear('gold', [
         [0, '#ffe590'],
         [1, '#e29f1c'],
      ]),
      art:
         `<path d="M29.5 33.5 47 51M41 45.5l4-4M45.5 50l3-3" stroke="url(#gold)" stroke-width="5" ${ROUND}/>` +
         '<circle cx="23" cy="27" r="10" fill="url(#gold)"/>',
      over: '<circle cx="21" cy="25" r="3.4" fill="#2a3456"/>',
   },
   pager: {
      bg: ['#ffb64f', '#ee6609'],
      art:
         '<path d="M31 21.5C26 18 19.5 17 13 18v26c6.5-1 13 0 18 3.5zM33 21.5C38 18 44.5 17 51 18v26c-6.5-1-13 0-18 3.5z" fill="url(#w)"/>',
      over: `<path d="M17 25.5c3.5-.4 6.5 0 10 1.2M17 31c3.5-.4 6.5 0 10 1.2M17 36.5c3.5-.4 6.5 0 10 1.2M37 26.7c3.5-1.2 6.5-1.6 10-1.2M37 32.2c3.5-1.2 6.5-1.6 10-1.2M37 37.7c3.5-1.2 6.5-1.6 10-1.2" stroke="#f7b46c" stroke-width="1.8" ${ROUND}/>`,
      shade: '#943b00',
   },
   database: {
      bg: ['#8e93ff', '#3c42d2'],
      art:
         '<path d="M17 20v24c0 3.6 6.7 6.5 15 6.5S47 47.6 47 44V20z" fill="url(#w)"/>' +
         '<ellipse cx="32" cy="20" rx="15" ry="6" fill="#fff"/>',
      over:
         '<ellipse cx="32" cy="20" rx="11.5" ry="3.8" fill="#e3e5ff"/>' +
         '<path d="M17 28c0 3.6 6.7 6.5 15 6.5S47 31.6 47 28M17 36c0 3.6 6.7 6.5 15 6.5S47 39.6 47 36" fill="none" stroke="#8a8ff5" stroke-width="1.8"/>',
      shade: '#161a7a',
   },
   // ---- a session's own icon (an emoji or a Nerd Fonts glyph) goes on this
   blank: {
      bg: ['#ffffff', '#e4e8ee'],
   },
   // ---- blocks that run no program
   screen: {
      bg: ['#f5f6f8', '#cdd2da'],
      defs: linear(
         'wall',
         [
            [0, '#4f8bff'],
            [0.55, '#b45cff'],
            [1, '#ff7a96'],
         ],
         { x1: 0, y1: 0, x2: 1, y2: 1 },
      ),
      art:
         '<path d="M28 42h8l1.5 7h-11z" fill="#a9b0ba"/><rect x="21" y="48.5" width="22" height="3" rx="1.5" fill="#c1c7cf"/>' +
         '<rect x="11" y="15" width="42" height="28" rx="4" fill="#1d2027"/>',
      over: '<rect x="13.5" y="17.5" width="37" height="23" rx="2" fill="url(#wall)"/>',
   },
   board: {
      bg: PAPER,
      under:
         '<rect x="11" y="12.5" width="12" height="39" rx="3.5" fill="#d7dce5" opacity=".75"/>' +
         '<rect x="26" y="12.5" width="12" height="39" rx="3.5" fill="#d7dce5" opacity=".75"/>' +
         '<rect x="41" y="12.5" width="12" height="39" rx="3.5" fill="#d7dce5" opacity=".75"/>',
      art:
         '<rect x="12.5" y="14.5" width="9" height="8" rx="2" fill="#ff7d63"/><rect x="12.5" y="24.5" width="9" height="8" rx="2" fill="#ff7d63"/>' +
         '<rect x="27.5" y="14.5" width="9" height="8" rx="2" fill="#ffc531"/><rect x="27.5" y="24.5" width="9" height="8" rx="2" fill="#ffc531"/>' +
         '<rect x="27.5" y="34.5" width="9" height="8" rx="2" fill="#ffc531"/><rect x="42.5" y="14.5" width="9" height="8" rx="2" fill="#30c477"/>',
   },
   workplane: {
      bg: PAPER,
      under: `<g fill="#c3cad6">${[8, 20, 32, 44, 56]
         .flatMap(x => [8, 20, 32, 44, 56].map(y => `<circle cx="${x}" cy="${y}" r="1.3"/>`))
         .join('')}</g>`,
      art:
         '<rect x="9" y="12" width="31" height="27" rx="6" fill="#232a35"/>' +
         '<rect x="44" y="33" width="12" height="18" rx="4" fill="#2f9e8a"/>',
      over:
         '<path d="M15.5 21.5l4.5 4-4.5 4" fill="none" stroke="#74e3c9" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/>' +
         '<path d="M24.5 29.5h8.5" stroke="#8d97a8" stroke-width="2.4" stroke-linecap="round"/>' +
         '<path d="M40 25.5h6.5a3.5 3.5 0 0 1 3.5 3.5v4" fill="none" stroke="#2f9e8a" stroke-width="1.8" stroke-linecap="round" stroke-dasharray="2.4 2.6"/>',
   },
   // ---- files
   note: {
      bg: ['#ffffff', '#efeff2'],
      defs: linear('band', [
         [0, '#ffda52'],
         [1, '#fbc219'],
      ]),
      under:
         '<rect width="64" height="21" fill="url(#band)"/><path d="M0 21h64" stroke="#e2a90e" stroke-width="1.2"/>' +
         '<path d="M11 31h42M11 38.5h42M11 46h42" stroke="#d2d2d8" stroke-width="1.6"/>',
   },
   markdown: {
      bg: ['#7186a3', '#33445b'],
      art:
         '<path d="M11 43V21h5.5l5.5 8 5.5-8H33v22h-5.5V31.5L22 39l-5.5-7.5V43z" fill="url(#w)" stroke="url(#w)" stroke-width="1.4" stroke-linejoin="round"/>' +
         '<path d="M41.5 21h5.5v12h5.5L44.25 43 36 33h5.5z" fill="url(#w)" stroke="url(#w)" stroke-width="1.4" stroke-linejoin="round"/>',
      shade: '#0f1828',
   },
   image: {
      bg: ['#80cdff', '#2a7de6'],
      under: '<circle cx="44" cy="20" r="6" fill="#ffe26a"/>',
      art:
         '<path d="M-2 58 22 27l10 12 7-7 27 26z" fill="#d3ebff"/>' +
         '<path d="M-2 58c10-11 20-15 31-12s20 0 37-6v18z" fill="#fff"/>',
      shade: '#0b3f8f',
   },
   vector: {
      bg: PAPER,
      art:
         `<path d="M15 45C19 20 45 44 49 19" stroke="#e0368a" stroke-width="3.6" ${ROUND}/>` +
         '<path d="M15 45 19 20M49 19l-4 25" stroke="#2f7cf6" stroke-width="1.8"/>' +
         '<circle cx="19" cy="20" r="2.6" fill="#2f7cf6"/><circle cx="45" cy="44" r="2.6" fill="#2f7cf6"/>' +
         '<rect x="11.5" y="41.5" width="7" height="7" rx="1" fill="#fff" stroke="#2f7cf6" stroke-width="2"/>' +
         '<rect x="45.5" y="15.5" width="7" height="7" rx="1" fill="#fff" stroke="#2f7cf6" stroke-width="2"/>',
   },
   model: {
      bg: ['#404a60', '#121620'],
      art:
         '<path d="M32 16.5 45.6 24.4 32 32.3 18.4 24.4z" fill="#adc0ff"/>' +
         '<path d="M18.4 24.4 32 32.3V48L18.4 40.1z" fill="#6a82f0"/>' +
         '<path d="M32 32.3 45.6 24.4v15.7L32 48z" fill="#3e56cc"/>',
   },
   code: {
      bg: PAPER,
      art:
         `<path d="M23 21 12 32l11 11M41 21l11 11-11 11" stroke="#2f6fed" stroke-width="5" ${ROUND}/>` +
         `<path d="M35.5 17 28.5 47" stroke="#93b3f7" stroke-width="4.5" ${ROUND}/>`,
   },
   script: {
      bg: PAPER,
      art: `<path d="M15 22l11 10-11 10M31 43h17" stroke="#16a34a" stroke-width="5.5" ${ROUND}/>`,
   },
   data: {
      bg: PAPER,
      art: `<path d="M26 15c-5 0-6 2-6 6v5c0 3-1.5 5-5 6 3.5 1 5 3 5 6v5c0 4 1 6 6 6M38 15c5 0 6 2 6 6v5c0 3 1.5 5 5 6-3.5 1-5 3-5 6v5c0 4-1 6-6 6" stroke="#ea6a16" stroke-width="4.5" ${ROUND}/>`,
   },
   lock: {
      bg: PAPER,
      defs: linear('gold', [
         [0, '#ffd85e'],
         [1, '#efa418'],
      ]),
      art:
         '<path d="M23.5 30v-6a8.5 8.5 0 0 1 17 0v6" fill="none" stroke="#8b94a4" stroke-width="4.8"/>' +
         '<rect x="16" y="29" width="32" height="22" rx="6" fill="url(#gold)"/>',
      over: '<circle cx="32" cy="38" r="3.2" fill="#8c5b00"/><path d="M30.6 39.5h2.8l.8 6h-4.4z" fill="#8c5b00"/>',
   },
   text: {
      bg: PAPER,
      under:
         `<path d="M14 20h28" stroke="#4b5260" stroke-width="4" ${ROUND}/>` +
         `<path d="M14 29h36M14 36.5h36M14 44h24" stroke="#a0a6b1" stroke-width="3" ${ROUND}/>`,
   },
   archive: {
      bg: PAPER,
      art:
         '<path d="M15 27h34v19.5a3.5 3.5 0 0 1-3.5 3.5h-27a3.5 3.5 0 0 1-3.5-3.5z" fill="#c4874a"/>' +
         '<rect x="12" y="17" width="40" height="10" rx="3" fill="#dca46a"/>',
      over: '<rect x="26" y="31.5" width="12" height="4" rx="2" fill="#87521f"/>',
   },
   pdf: {
      bg: ['#ff5d55', '#c61f18'],
      art: `<path d="${PAGE}" fill="#fff"/>`,
      over:
         `<path d="${FOLD}" fill="#ffc9c4"/>` +
         `<path d="M22.5 31h19M22.5 37h19M22.5 43h12" stroke="#f0a9a4" stroke-width="2.4" ${ROUND}/>`,
      shade: '#6e0905',
   },
   video: {
      bg: ['#9481ff', '#4c2dd8'],
      art: '<path d="M23 19.8v24.4c0 1.6 1.7 2.5 3 1.7l19.6-12.2c1.3-.8 1.3-2.6 0-3.4L26 18.1c-1.3-.8-3 .1-3 1.7z" fill="url(#w)" stroke="url(#w)" stroke-width="2" stroke-linejoin="round"/>',
      shade: '#1f0d80',
   },
   audio: {
      bg: ['#ff6d88', '#ec1d43'],
      art:
         '<path d="M27 22.5 47 17.5V23L27 28z" fill="url(#w)"/>' +
         `<path d="M27 25v18M47 20v18" stroke="url(#w)" stroke-width="3.4" ${ROUND}/>` +
         '<ellipse cx="22.5" cy="43.5" rx="5.6" ry="4.4" transform="rotate(-18 22.5 43.5)" fill="url(#w)"/>' +
         '<ellipse cx="42.5" cy="38" rx="5.6" ry="4.4" transform="rotate(-18 42.5 38)" fill="url(#w)"/>',
      shade: '#7a0018',
   },
   binary: {
      bg: ['#212830', '#090d11'],
      art:
         `<path d="M17.5 19.5l2.5-2.5v12M44 19.5l2.5-2.5v12M32 37.5l2.5-2.5v12M44 37.5l2.5-2.5v12" stroke="#43e08e" stroke-width="3" ${ROUND}/>` +
         '<rect x="29" y="17" width="7" height="12" rx="3.5" fill="none" stroke="#43e08e" stroke-width="3"/>' +
         '<rect x="15.5" y="35" width="7" height="12" rx="3.5" fill="none" stroke="#43e08e" stroke-width="3" opacity=".55"/>',
   },
   document: {
      bg: ['#f2f4f8', '#d5dae3'],
      art: `<path d="${PAGE}" fill="#fff"/>`,
      over: `<path d="${FOLD}" fill="#dce1e9"/>`,
   },
};

/** The `#w` fill: white, cooling toward the bottom of the art. */
const WHITE = linear(
   'w',
   [
      [0, '#ffffff'],
      [1, '#e2e8f1'],
   ],
   { x1: 0, y1: 12, x2: 0, y2: 52, user: true },
);
/** The rim, as on Tern's icon: a hairline of light, brightest along the top. */
const RIM = linear('rim', [
   [0, '#fff', 0.3],
   [0.18, '#fff', 0.07],
   [0.8, '#fff', 0.04],
   [1, '#fff', 0.12],
]);
/** The light from above, as on Tern's icon. */
const LIGHT =
   '<radialGradient id="light"><stop offset="0" stop-color="#fff" stop-opacity=".11"/>' +
   '<stop offset="1" stop-color="#fff" stop-opacity="0"/></radialGradient>';

/** `markup` painted in `color` throughout: the art's silhouette for its shadow. */
function silhouette(markup: string, color: string): string {
   return markup
      .replace(/ (fill|stroke)="(?!none)[^"]*"/g, ` $1="${color}"`)
      .replace(/ (stroke-opacity|fill-opacity)="[^"]*"/g, '');
}

/** One tile's SVG document. */
function render(tile: Tile): string {
   const [top, bottom] = tile.bg;
   const direction = tile.diag ? { x1: 0, y1: 0, x2: 1, y2: 1 } : undefined;
   const bg = linear(
      'bg',
      [
         [0, top],
         [1, bottom],
      ],
      direction,
   );
   const shade = tile.shade ?? '#000';
   const lifted = tile.art
      ? `<g transform="translate(0 2.2)" opacity=".1">${silhouette(tile.art, shade)}</g>` +
        `<g transform="translate(0 .9)" opacity=".16">${silhouette(tile.art, shade)}</g>` +
        tile.art
      : '';
   const used = [tile.under, tile.art, tile.over].join('');
   const defs = [bg, used.includes('url(#w)') ? WHITE : '', RIM, LIGHT, tile.defs ?? ''].join('');
   return [
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">',
      `<defs>${defs}<clipPath id="sq"><path d="${SQUIRCLE}"/></clipPath></defs>`,
      '<g transform="scale(.25)">',
      `<path d="${SQUIRCLE}" fill="url(#bg)"/>`,
      '<g clip-path="url(#sq)">',
      '<ellipse cx="32" cy="0" rx="40" ry="24.8" fill="url(#light)"/>',
      tile.under ?? '',
      lifted,
      tile.over ?? '',
      `<path d="${SQUIRCLE}" fill="none" stroke="url(#rim)" stroke-width=".7"/>`,
      '</g></g></svg>',
      '',
   ].join('\n');
}

for (const file of readdirSync(SVG)) {
   if (file.startsWith(PREFIX) && !(file.slice(PREFIX.length, -'.svg'.length) in TILES)) {
      rmSync(join(SVG, file));
   }
}
let count = 0;
for (const name in TILES) {
   const tile = TILES[name];
   if (tile) {
      writeFileSync(join(SVG, `${PREFIX}${name}.svg`), render(tile));
      count++;
   }
}
console.log(`${count} tiles in ${SVG}`);
