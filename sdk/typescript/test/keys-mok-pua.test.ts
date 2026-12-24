import { describe, expect, test } from 'bun:test';
import { KeyDecoder, type Key } from '../src/keys.js';

type Sig = [string, string | null, boolean, boolean, boolean, boolean];

function sig(keys: Key[]): Sig[] {
   return keys.map(k => [k.name, k.text ?? null, k.ctrl, k.alt, k.shift, k.meta]);
}

function decodeAll(bytes: number[], split?: number): Key[] {
   const d = new KeyDecoder();
   const raw = Uint8Array.from(bytes);
   if (split === undefined) {
      const out = [...d.feed(raw), ...d.flush()];
      return out;
   }
   return [...d.feed(raw.subarray(0, split)), ...d.feed(raw.subarray(split)), ...d.flush()];
}

function expectWholeAndSplits(seq: string, want: Sig[]): void {
   const bytes = Array.from(new TextEncoder().encode(seq));
   expect(sig(decodeAll(bytes))).toEqual(want);
   for (let split = 1; split < bytes.length; split++) {
      expect(sig(decodeAll(bytes, split))).toEqual(want);
   }
}

describe('modifyOtherKeys private-use and case folding', () => {
   test('decodes private-use symbols above Tern functional table', () => {
      for (const code of [57455, 57504, 57523, 63743]) {
         expectWholeAndSplits(`\x1b[27;5;${code}~`, [
            [String.fromCodePoint(code), null, true, false, false, false],
         ]);
         expectWholeAndSplits(`\x1b[27;3;${code}~`, [
            [String.fromCodePoint(code), null, false, true, false, false],
         ]);
      }
      expectWholeAndSplits('\x1b[57504;5u', [['\ue0a0', null, true, false, false, false]]);
      expectWholeAndSplits('\x1b[57504;3u', [['\ue0a0', null, false, true, false, false]]);
   });

   test('keeps Tern functional PUA codes and invalid code points dropped', () => {
      for (const code of [57344, 57400, 57414, 57454, 31, 128, 0xd800, 0x110000]) {
         expectWholeAndSplits(`\x1b[27;5;${code}~`, []);
      }
      for (const code of [57344, 57454]) {
         expectWholeAndSplits(`\x1b[${code}u`, []);
      }
   });

   test('typed private-use characters are text whatever their range', () => {
      expectWholeAndSplits('\ue000', [['\ue000', '\ue000', false, false, false, false]]);
      expectWholeAndSplits('\x1b\ue06e', [['\ue06e', null, false, true, false, false]]);
   });

   test('keeps expanding lowercase names as one character', () => {
      expectWholeAndSplits('\x1b[27;5;304~', [['İ', null, true, false, false, false]]);
      expectWholeAndSplits('\x1b[27;3;304~', [['İ', null, false, true, false, false]]);
      expectWholeAndSplits('\x1b[27;5;65~', [['a', null, true, false, true, false]]);
   });
});

test('modifyOtherKeys and plain input share normalization for expanding lowercase', () => {
   const typed = sig(decodeAll(Array.from(new TextEncoder().encode('İ'))));
   expect(typed).toEqual([['İ', 'İ', false, false, false, false]]);
   expectWholeAndSplits('\x1b[27;1;304~', typed);
});

test('cased letters outside the BMP fold by code point, not UTF-16 unit count', () => {
   const deseret = '\u{10400}';
   const lower = '\u{10428}';
   expectWholeAndSplits(deseret, [[lower, deseret, false, false, true, false]]);
   expectWholeAndSplits('\x1b[27;1;66560~', [[lower, deseret, false, false, true, false]]);
   expectWholeAndSplits('\x1b[27;5;66560~', [[lower, null, true, false, true, false]]);
   expectWholeAndSplits('\x1b[66560;5u', [[lower, null, true, false, true, false]]);
});

describe('cursor reports versus tmux modified F3', () => {
   test('drops cursor position reports instead of reporting F3', () => {
      for (const seq of [
         '\x1b[12;40R',
         '\x1b[1;1R',
         '\x1b[R',
         '\x1b[1R',
         '\x1b[1;17R',
         '\x1b[2;5R',
      ]) {
         expectWholeAndSplits(seq, []);
      }
   });

   test('decodes tmux modified F3 CSI 1;2..16 R with modifiers', () => {
      expectWholeAndSplits('\x1b[1;2R', [['f3', null, false, false, true, false]]);
      expectWholeAndSplits('\x1b[1;5R', [['f3', null, true, false, false, false]]);
      expectWholeAndSplits('\x1b[1;3R', [['f3', null, false, true, false, false]]);
      expectWholeAndSplits('\x1b[1;4R', [['f3', null, false, true, true, false]]);
   });

   test('keeps SS3 ESC O R as unmodified F3', () => {
      expectWholeAndSplits('\x1bOR', [['f3', null, false, false, false, false]]);
   });
});

describe('Alt+Escape followed by an unfinished sequence', () => {
   test('flush releases Alt+Escape and keeps literal introducer', () => {
      for (const [tail, name, text, shift] of [
         ['[', '[', '[', false],
         ['O', 'o', 'O', true],
      ] as const) {
         const d = new KeyDecoder();
         const raw = new TextEncoder().encode(`\x1b\x1b${tail}`);
         expect(sig(d.feed(raw))).toEqual([]);
         expect(sig(d.flush())).toEqual([
            ['escape', null, false, true, false, false],
            [name, text, false, false, shift, false],
         ]);
         expect(d.pending).toBe(false);
      }
   });

   test('drops sequences with parameters after Alt+Escape on flush', () => {
      const raw = new TextEncoder().encode('\x1b\x1b[1;5');
      for (let split = 0; split <= raw.length; split++) {
         const d = new KeyDecoder();
         expect(sig(d.feed(raw.subarray(0, split)))).toEqual([]);
         expect(sig(d.feed(raw.subarray(split)))).toEqual([]);
         expect(sig(d.flush())).toEqual([]);
         expect(d.pending).toBe(false);
         expect(sig(d.feed(new TextEncoder().encode('z')))).toEqual([
            ['z', 'z', false, false, false, false],
         ]);
      }
   });

   test('complete sequences after Alt+Escape still decode as modified', () => {
      expectWholeAndSplits('\x1b\x1b[A', [['up', null, false, true, false, false]]);
      expectWholeAndSplits('\x1b\x1ba', [
         ['escape', null, false, true, false, false],
         ['a', 'a', false, false, false, false],
      ]);
   });
});
