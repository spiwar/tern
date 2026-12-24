import { describe, expect, test } from 'bun:test';
import { KeyDecoder, type Key } from '../src/index.js';

const encoder = new TextEncoder();

function decode(text: string): Key[] {
   const decoder = new KeyDecoder();
   return [...decoder.feed(encoder.encode(text)), ...decoder.flush()];
}

describe('KeyDecoder modifiers', () => {
   test('kitty meta modifier sets meta on cursor and character keys', () => {
      expect(decode('\x1b[1;33D')).toEqual([
         { name: 'left', shift: false, alt: false, ctrl: false, meta: true },
      ]);
      expect(decode('\x1b[97;33u')).toEqual([
         { name: 'a', shift: false, alt: false, ctrl: false, meta: true },
      ]);
   });

   test('kitty meta combines with shift and with the other modifier bits', () => {
      expect(decode('\x1b[97;34u')).toEqual([
         { name: 'a', shift: true, alt: false, ctrl: false, meta: true },
      ]);
      expect(decode('\x1b[97;40u')).toEqual([
         { name: 'a', shift: true, alt: true, ctrl: true, meta: true },
      ]);
   });

   test('kitty super modifier and unmodified keys are unchanged', () => {
      expect(decode('\x1b[1;9D')).toEqual([
         { name: 'left', shift: false, alt: false, ctrl: false, meta: true },
      ]);
      expect(decode('\x1b[97u')).toEqual([
         { name: 'a', text: 'a', shift: false, alt: false, ctrl: false, meta: false },
      ]);
   });
});
