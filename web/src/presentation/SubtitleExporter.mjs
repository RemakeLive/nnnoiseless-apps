import { writeFile } from 'node:fs/promises';

function stamp(seconds) {
  const milliseconds = Math.round(seconds * 1000);
  const hours = String(Math.floor(milliseconds / 3600000)).padStart(2, '0');
  const rest = new Date(milliseconds).toISOString().slice(13, 23).replace('.', ',');
  return hours + rest;
}
const iso = { en: 'eng', es: 'spa', 'pt-BR': 'por', fr: 'fra', it: 'ita', ja: 'jpn', zh: 'zho', hi: 'hin', de: 'deu' };

export function srt(captions, duration, rate) {
  return captions.map(({ start, text }, i) =>
    (i + 1) + '\n' + stamp(start / rate) + ' --> ' + stamp((captions[i + 1]?.start ?? duration) / rate) + '\n' +
    text + '\n').join('\n');
}

export async function writeTracks(prefix, tracks, duration, rate) {
  return Promise.all(Object.entries(tracks).map(async ([code, captions]) => {
    const path = prefix + '.' + code + '.srt';
    await writeFile(path, srt(captions, duration, rate));
    return { path, code };
  }));
}

// A single encoded picture and audio stream can carry every translated track.
// Use language names too, since new BCP 47 tags may have no MP4 code here.
export function muxOptions(files, names, voice) {
  const inputs = files.flatMap(({ path }) => ['-f', 'srt', '-i', path]);
  const maps = files.flatMap(({ code }, i) => [
    '-map', (i + 2) + ':s:0',
    '-metadata:s:s:' + i, 'language=' + (iso[code] ?? 'und'),
    '-metadata:s:s:' + i, 'handler_name=' + names[code],
    '-disposition:s:' + i, code === voice ? 'default' : '0',
  ]);
  return [...inputs, '-map', '0:v:0', '-map', '1:a:0', '-metadata:s:a:0', 'language=' + (iso[voice] ?? 'und'),
    ...maps, ...(files.length ? ['-c:s', 'mov_text'] : [])];
}
