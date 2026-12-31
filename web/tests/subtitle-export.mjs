import assert from 'node:assert/strict';
import { test } from 'node:test';
import { srt } from '../src/presentation/SubtitleExporter.mjs';

test('SRT timestamps retain elapsed hours across midnight', () => {
  assert.equal(srt([{ start: 86399999, text: 'First' }, { start: 86400001, text: 'Second' }], 360000000, 1000),
    '1\n23:59:59,999 --> 24:00:00,001\nFirst\n\n2\n24:00:00,001 --> 100:00:00,000\nSecond\n');
});
