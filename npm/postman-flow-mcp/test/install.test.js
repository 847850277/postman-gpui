'use strict';

const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { createHash } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const test = require('node:test');
const { gzipSync } = require('node:zlib');
const { extractBinary } = require('../lib/archive');
const { releaseAsset, checksum, resolveBinary } = require('../lib/install');
const { version } = require('../package.json');

const tag = `v${version}`;
const asset = 'postman-g-linux-x86_64.tar.gz';
const digest = data => createHash('sha256').update(data).digest('hex');

test('release assets and executable names match all five supported targets', () => {
  for (const [platform, arch, archive] of [
    ['darwin', 'arm64', 'postman-g-macos-universal.tar.gz'],
    ['darwin', 'x64', 'postman-g-macos-universal.tar.gz'],
    ['linux', 'x64', asset],
    ['linux', 'arm64', 'postman-g-linux-aarch64.tar.gz'],
    ['win32', 'x64', 'postman-g-windows-x86_64.zip'],
  ]) {
    assert.deepEqual(releaseAsset(platform, arch), { archive, binary: platform === 'win32' ? 'postman-g.exe' : 'postman-g' });
  }
  for (const target of [['win32', 'arm64'], ['darwin', 'ia32'], ['linux', 'riscv64'], ['freebsd', 'x64']]) {
    assert.throws(() => releaseAsset(...target), /Unsupported platform .*cargo install .*--tag v/);
  }
});

test('accepts text, binary and ./ SHA256SUMS markers including CRLF and uppercase hex', () => {
  const sha = digest('expected');
  for (const marker of [' ', '  ./', ' *', ' *./', '\t']) {
    assert.equal(checksum(`${sha}  ./other\r\n${sha.toUpperCase()}${marker}${asset}\r\n`, asset), sha);
  }
});

test('rejects missing, duplicate and malformed checksums, even beside a valid match', () => {
  const sha = digest('expected');
  const valid = `${sha}  ./${asset}`;
  for (const input of [
    '', `${sha}  ${asset}.bak`, `${sha}  folder/${asset}`, `${sha}  * ${asset}`,
    `${valid}\n${sha} *${asset}`, `${valid}\ninvalid  ./${asset}`, `${valid} more`,
    `${sha.slice(1)}  ${asset}`, `${sha}0  ${asset}`, `g${sha.slice(1)}  ${asset}`,
  ]) {
    assert.throws(() => checksum(input, asset), /SHA256SUMS/);
  }
});

function tar({ name = 'postman-g', type = '0', prefix = '', body = 'binary', duplicate = false } = {}) {
  const header = Buffer.alloc(512);
  header.write(name);
  header.write(Buffer.byteLength(body).toString(8).padStart(11, '0'), 124);
  header.fill(32, 148, 156);
  header.write(type, 156);
  header.write('ustar', 257);
  header.write(prefix, 345);
  const sum = header.reduce((total, byte) => total + byte, 0);
  header.write(sum.toString(8).padStart(6, '0') + '\0 ', 148);
  const member = Buffer.concat([header, Buffer.from(body)], 1024);
  return gzipSync(Buffer.concat(duplicate ? [member, member] : [member], 3072));
}

test('tar requires exactly one nonempty regular executable at the root', () => {
  assert.equal(extractBinary(tar({ name: './postman-g' }), 'postman-g').toString(), 'binary');
  for (const options of [
    { name: '../postman-g' }, { name: '/postman-g' }, { name: 'postman-g ' }, { name: 'other' }, { prefix: '..' },
    { type: '2' }, { type: '1' }, { type: '5' }, { type: 'x' }, { duplicate: true }, { body: '' },
  ]) {
    assert.throws(() => extractBinary(tar(options), 'postman-g'), /regular file/);
  }
  assert.throws(() => extractBinary(Buffer.from('invalid gzip'), 'postman-g'));
});

function temporary(t) {
  const root = fs.mkdtempSync(join(tmpdir(), 'postman flow '));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  return root;
}

async function mirror(t, routes) {
  const requests = [];
  function reply(path) {
    requests.push(path);
    const { status = 200, location, body } = routes[path] || { status: 404 };
    return { status, headers: location ? { Location: location } : {}, body };
  }
  const server = http.createServer((req, res) => {
    const { status, headers, body } = reply(req.url);
    res.writeHead(status, headers);
    res.end(body);
  });
  server.listen(0, '127.0.0.1');
  try {
    await once(server, 'listening');
  } catch (error) {
    if (error.code !== 'EPERM' || error.syscall !== 'listen') throw error;
    // Some sandboxes forbid even loopback. Exercise the same routes and
    // assertions with in-memory responses, leaving the downloader unchanged.
    t.diagnostic('Loopback disabled (EPERM), using in-memory HTTP responses');
    const original = global.fetch;
    t.after(() => { global.fetch = original; });
    global.fetch = async url => {
      const { status, headers, body } = reply(url.pathname);
      return new Response(body, { status, headers });
    };
    return { url: 'http://127.0.0.1/downloads/', requests };
  }
  t.after(() => {
    server.close();
    server.closeAllConnections();
  });
  return { url: `http://127.0.0.1:${server.address().port}/downloads/`, requests };
}

const archivePath = `/downloads/${tag}/${asset}`;
const sumsPath = `/downloads/${tag}/SHA256SUMS`;
const manifest = data => `${digest(data)}  ./${asset}\n`;

test('follows relative redirects, verifies both files and reuses the versioned cache', async t => {
  const root = temporary(t);
  const data = tar();
  const { url, requests } = await mirror(t, {
    [archivePath]: { status: 302, location: '/cdn/archive' },
    [sumsPath]: { status: 307, location: 'checksums' },
    '/cdn/archive': { body: data },
    [`/downloads/${tag}/checksums`]: { body: manifest(data) },
  });
  const env = { POSTMAN_FLOW_MCP_CACHE_DIR: root, POSTMAN_FLOW_MCP_BASE_URL: url };
  const target = await resolveBinary(env, 'linux', 'x64');
  assert.equal(target, join(root, tag, 'linux-x64', 'postman-g'));
  assert.equal(fs.readFileSync(target, 'utf8'), 'binary');
  if (process.platform !== 'win32') assert.equal(fs.statSync(target).mode & 0o777, 0o755);
  assert.equal(await resolveBinary(env, 'linux', 'x64'), target);
  assert.deepEqual(requests.sort(), [archivePath, sumsPath, '/cdn/archive', `/downloads/${tag}/checksums`].sort());
});

test('refuses HTTP, checksum and extraction failures and cleans up staging files', async t => {
  const root = temporary(t);
  const routes = {};
  const { url } = await mirror(t, routes);
  const env = { POSTMAN_FLOW_MCP_CACHE_DIR: root, POSTMAN_FLOW_MCP_BASE_URL: url };
  const data = tar();
  const invalid = Buffer.from('not an archive');
  for (const [archive, sums, reason] of [
    [{ status: 404 }, { body: manifest(data) }, /404/],
    [{ body: data }, { status: 503 }, /SHA256SUMS.*503/],
    [{ status: 301 }, { body: manifest(data) }, /301/],
    [{ status: 308, location: archivePath }, { body: manifest(data) }, /Too many/],
    [{ status: 302, location: 'file:///bad' }, { body: manifest(data) }, /Unsafe/],
    [{ body: data }, { body: Buffer.alloc(1024 * 1024 + 1) }, /exceeds size limit/],
    [{ body: invalid }, { body: manifest(data) }, /SHA-256 mismatch/],
    [{ body: invalid }, { body: manifest(data).repeat(2) }, /Duplicate/],
    [{ body: invalid }, { body: 'bad' }, /Invalid SHA256SUMS/],
    [{ body: invalid }, { body: manifest(invalid) }, /header check/],
    [{ body: tar({ type: '2' }) }, { body: manifest(tar({ type: '2' })) }, /regular file/],
  ]) {
    routes[archivePath] = archive;
    routes[sumsPath] = sums;
    await assert.rejects(resolveBinary(env, 'linux', 'x64'), reason);
    assert.deepEqual(fs.readdirSync(join(root, tag, 'linux-x64')), []);
  }
});

test('cache hits reject symlinks, empty or non-executable files', { skip: process.platform === 'win32' }, async t => {
  const root = temporary(t);
  const directory = join(root, tag, 'linux-x64');
  const target = join(directory, 'postman-g');
  const load = () => resolveBinary({ POSTMAN_FLOW_MCP_CACHE_DIR: root }, 'linux', 'x64');
  fs.mkdirSync(directory, { recursive: true });
  fs.symlinkSync(process.execPath, target);
  await assert.rejects(load(), /Invalid executable/);
  fs.unlinkSync(target);
  fs.writeFileSync(target, '', { mode: 0o600 });
  await assert.rejects(load(), /Invalid executable/);
  fs.writeFileSync(target, 'not executable');
  await assert.rejects(load(), /EACCES/);
});

test('two cold launchers share only complete binaries and never log to stdout', {
  skip: process.platform === 'win32', timeout: 15000,
}, async t => {
  const root = temporary(t);
  const { archive } = releaseAsset(process.platform, process.arch);
  const body = '#!/bin/sh\nprintf "%s\\n" "$@"\nexit 19\n';
  const data = tar({ body });
  fs.writeFileSync(join(root, archive), data);
  fs.writeFileSync(join(root, 'SHA256SUMS'), `${digest(data)} *${archive}\n`);
  // Synchronize two independent installers at the first fetch, without GitHub.
  fs.writeFileSync(join(root, 'mirror.cjs'), `
    const fs = require('node:fs');
    const delay = require('node:timers/promises').setTimeout;
    global.fetch = async (url) => {
      const file = require('node:path').basename(url.pathname);
      fs.appendFileSync('urls', url.href + '\\n');
      fs.writeFileSync('waiting-' + process.pid, '');
      while (fs.readdirSync('.').filter(f => f.startsWith('waiting-')).length < 2) await delay(10);
      return new Response(fs.readFileSync(file));
    };
  `);
  async function run(i) {
    const stdout = join(root, `stdout-${i}`);
    const stderr = join(root, `stderr-${i}`);
    const out = fs.openSync(stdout, 'w');
    const err = fs.openSync(stderr, 'w');
    const child = spawn(process.execPath,
      ['--require', './mirror.cjs', require.resolve('../bin/postman-flow-mcp'), '--root', root], {
        cwd: root, stdio: ['ignore', out, err], timeout: 10000,
        env: { ...process.env, POSTMAN_FLOW_MCP_CACHE_DIR: root, POSTMAN_FLOW_MCP_BINARY: '', POSTMAN_FLOW_MCP_BASE_URL: '' },
      });
    fs.closeSync(out);
    fs.closeSync(err);
    const [code] = await once(child, 'exit');
    const log = fs.readFileSync(stderr, 'utf8');
    assert.equal(code, 19, log);
    assert.equal(fs.readFileSync(stdout, 'utf8'), `mcp\n--root\n${root}\n`);
    return log;
  }
  const logs = await Promise.all([run(1), run(2)]);
  for (const log of logs) assert.match(log, /Downloading/);
  assert.equal(await run(3), '');
  const base = `https://github.com/847850277/postman-gpui/releases/download/${tag}/`;
  assert.deepEqual(fs.readFileSync(join(root, 'urls'), 'utf8').trim().split('\n').sort(),
    [archive, 'SHA256SUMS', archive, 'SHA256SUMS'].map(file => base + file).sort());
  const directory = join(root, tag, `${process.platform}-${process.arch}`);
  assert.deepEqual(fs.readdirSync(directory), ['postman-g']);
  assert.equal(fs.readFileSync(join(directory, 'postman-g'), 'utf8'), body);
});
