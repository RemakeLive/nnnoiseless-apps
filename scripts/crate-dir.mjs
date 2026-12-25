// Resolve the same Git checkout as the native application.
import { execFileSync } from 'node:child_process';
import { dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const manifest = fileURLToPath(new URL('../app/Cargo.toml', import.meta.url));
const metadata = JSON.parse(execFileSync('cargo', [
  'metadata', '--locked', '--format-version', '1', '--manifest-path', manifest,
  '--filter-platform', 'wasm32-unknown-unknown',
], { encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 }));
const crate = metadata.packages.find(pkg => pkg.name === 'nnnoiseless');
if (!crate) throw new Error('Missing nnnoiseless dependency');
export const crateDir = dirname(crate.manifest_path);
if (process.argv[1] === fileURLToPath(import.meta.url)) console.log(crateDir);
