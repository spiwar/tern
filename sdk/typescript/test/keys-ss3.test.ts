import { describe, expect, test } from 'bun:test';
import { KeyDecoder, type Key } from '../src/index.js';

const encoder = new TextEncoder();

function decode(text: string): Key[] {
   const decoder = new KeyDecoder();
   return [...decoder.feed(encoder.encode(text)), ...decoder.flush()];
}

describe('KeyDecoder SS3 sequences', () => {
   test('decodes SS3 M (keypad Enter) as enter', () => {
      expect(decode('\x1bOM')).toEqual([
         { name: 'enter', shift: false, alt: false, ctrl: false, meta: false },
      ]);
      expect(decode('\x1bOM\x1bOM')).toEqual([
         { name: 'enter', shift: false, alt: false, ctrl: false, meta: false },
         { name: 'enter', shift: false, alt: false, ctrl: false, meta: false },
      ]);
   });

   test('applies alt and surrounding keys to SS3 M', () => {
      expect(decode('\x1b\x1bOMa')).toEqual([
         { name: 'enter', shift: false, alt: true, ctrl: false, meta: false },
         { name: 'a', text: 'a', shift: false, alt: false, ctrl: false, meta: false },
      ]);
   });

   test('keeps other SS3 keys and CSI M unchanged', () => {
      expect(decode('\x1bOP')).toEqual([
         { name: 'f1', shift: false, alt: false, ctrl: false, meta: false },
      ]);
      expect(decode('\x1b[M')).toEqual([]);
   });
});
