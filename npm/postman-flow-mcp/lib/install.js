'use strict';

const { createHash } = require('node:crypto');
const { constants, createWriteStream } = require('node:fs');
const { access, chmod, lstat, mkdir, mkdtemp, readFile, rename, rm, writeFile } = require('node:fs/promises');
const { homedir } = require('node:os');
const { join, resolve } = require('node:path');
const { pipeline } = require('node:stream/promises');
const { version } = require('../package.json');
const { extractBinary } = require('./archive');

const repository = 'https://github.com/847850277/postman-gpui';
const tag = `v${version}`;
const maxArchiveBytes = 128 * 1024 * 1024;
const maxManifestBytes = 1024 * 1024;

function releaseAsset(platform, arch) {
  const archive = {
    'darwin-arm64': 'postman-g-macos-universal.tar.gz',
    'darwin-x64': 'postman-g-macos-universal.tar.gz',
    'linux-x64': 'postman-g-linux-x86_64.tar.gz',
    'linux-arm64': 'postman-g-linux-aarch64.tar.gz',
    'win32-x64': 'postman-g-windows-x86_64.zip',
  }[`${platform}-${arch}`];
  if (!archive) {
    throw new Error(`Unsupported platform ${platform}/${arch}. Build from source with ` +
      `cargo install --git ${repository} --tag ${tag} postman-cli --bin postman-g --locked`);
  }
  return { archive, binary: platform === 'win32' ? 'postman-g.exe' : 'postman-g' };
}

function checksum(manifest, archive) {
  let digest;
  for (const line of manifest.split(/\r?\n/)) {
    if (!line) continue;
    const entry = /^([a-fA-F0-9]{64})[ \t]+\*?(?:\.\/)?([^\s*]+)$/.exec(line);
    if (!entry) throw new Error(`Invalid SHA256SUMS entry for release ${tag}`);
    if (entry[2] !== archive) continue;
    if (digest) throw new Error(`Duplicate SHA256SUMS entry for ${archive}`);
    digest = entry[1].toLowerCase();
  }
  if (!digest) throw new Error(`Missing SHA256SUMS entry for ${archive}`);
  return digest;
}

async function download(url, destination, limit) {
  const signal = AbortSignal.timeout(120_000);
  for (let redirects = 0; redirects <= 5; redirects++) {
    const response = await fetch(url, { signal, redirect: 'manual', headers: { 'accept-encoding': 'identity' } });
    if (!response.ok || !response.body) {
      await response.body?.cancel();
      const location = response.headers.get('location');
      if (!location || ![301, 302, 303, 307, 308].includes(response.status)) {
        throw new Error(`HTTP ${response.status}`);
      }
      const next = new URL(location, url);
      if (next.protocol !== 'https:' && !(url.protocol === 'http:' && next.protocol === 'http:')) {
        throw new Error('Unsafe download redirect');
      }
      url = next;
      continue;
    }
    await pipeline(async function* () {
      let size = 0;
      for await (const chunk of response.body) {
        size += chunk.length;
        if (size > limit) throw new Error('Download exceeds size limit');
        yield chunk;
      }
    }, createWriteStream(destination, { flags: 'wx', mode: 0o600 }));
    return;
  }
  throw new Error('Too many download redirects');
}

async function fetchRelease(directory, archive, base) {
  const url = new URL(`${base.replace(/\/+$/, '')}/${tag}/`);
  if (!['https:', 'http:'].includes(url.protocol) || url.search || url.hash) {
    throw new Error('POSTMAN_FLOW_MCP_BASE_URL must be an HTTP(S) directory URL');
  }
  // Let both writers close before removing the staging directory, even on failure.
  const files = [archive, 'SHA256SUMS'];
  const results = await Promise.allSettled(files.map((file) =>
    download(new URL(file, url), join(directory, file), file === archive ? maxArchiveBytes : maxManifestBytes)
  ));
  for (const [index, result] of results.entries()) {
    if (result.status === 'rejected') {
      throw new Error(`Could not download ${files[index]} for ${tag}: ${result.reason.message}`);
    }
  }
  const expected = checksum(await readFile(join(directory, 'SHA256SUMS'), 'utf8'), archive);
  const data = await readFile(join(directory, archive));
  if (createHash('sha256').update(data).digest('hex') !== expected) {
    throw new Error(`SHA-256 mismatch for ${archive}`);
  }
  return data;
}

function defaultCache(platform, env) {
  if (platform === 'win32') return join(env.LOCALAPPDATA || join(homedir(), 'AppData', 'Local'), 'postman-flow-mcp');
  if (platform === 'darwin') return join(homedir(), 'Library', 'Caches', 'postman-flow-mcp');
  return join(env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'postman-flow-mcp');
}

async function executable(file) {
  let entry;
  try {
    entry = await lstat(file);
  } catch (error) {
    if (error.code === 'ENOENT') return false;
    throw error;
  }
  if (!entry.isFile() || entry.size === 0) throw new Error(`Invalid executable at ${file}`);
  await access(file, constants.X_OK);
  return true;
}

async function resolveBinary(env = process.env, platform = process.platform, arch = process.arch) {
  if (env.POSTMAN_FLOW_MCP_BINARY) return resolve(env.POSTMAN_FLOW_MCP_BINARY);
  const { archive, binary } = releaseAsset(platform, arch);
  const cache = env.POSTMAN_FLOW_MCP_CACHE_DIR || defaultCache(platform, env);
  const directory = resolve(cache, tag, `${platform}-${arch}`);
  const target = join(directory, binary);
  if (await executable(target)) return target;

  await mkdir(directory, { recursive: true, mode: 0o700 });
  const staging = await mkdtemp(join(directory, '.download-'));
  try {
    console.error(`postman-flow-mcp: Downloading ${archive} (${tag})`);
    const base = env.POSTMAN_FLOW_MCP_BASE_URL || `${repository}/releases/download`;
    const data = await fetchRelease(staging, archive, base);
    const staged = join(staging, binary);
    await writeFile(staged, extractBinary(data, binary), { flag: 'wx', mode: 0o600 });
    if (process.platform !== 'win32') await chmod(staged, 0o755);
    await executable(staged);
    try {
      await rename(staged, target);
    } catch (error) {
      // Windows can refuse to replace an executable another client already started.
      if (!['EEXIST', 'EPERM', 'EACCES', 'EBUSY'].includes(error.code) || !await executable(target)) throw error;
    }
    return target;
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
}

module.exports = { releaseAsset, checksum, resolveBinary };
