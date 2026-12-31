import assert from 'node:assert/strict';
import { test } from 'node:test';
import { muxOptions } from '../src/presentation/SubtitleExporter.mjs';

test('unmapped audio and subtitle languages use the MP4 undetermined code', () => {
  const flags = muxOptions([{ code: 'ko', path: 'ko.srt' }], { ko: '한국어' }, 'ko');
  assert.deepEqual(flags.filter(value => value.startsWith('language=')), ['language=und', 'language=und']);
  assert.ok(flags.includes('handler_name=한국어'));
  assert.ok(flags.includes('default'));
  assert.ok(muxOptions([], {}, 'pt-BR').includes('language=por'));
});
