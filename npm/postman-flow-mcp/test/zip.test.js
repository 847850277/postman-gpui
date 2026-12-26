'use strict';

const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const test = require('node:test');
const { deflateRawSync } = require('node:zlib');
const { extractBinary } = require('../lib/archive');
const { resolveBinary } = require('../lib/install');
const { version } = require('../package.json');

const executable = 'postman-g.exe';
const bytes = Buffer.from('123456789');

function zip({ method = 8, flags = 0, name = executable, local = name, attributes = 0, crc = 0xcbf43926 } = {}) {
  const data = method === 8 ? deflateRawSync(bytes) : bytes;
  const sizes = Buffer.alloc(12);
  sizes.writeUInt32LE(crc);
  sizes.writeUInt32LE(data.length, 4);
  sizes.writeUInt32LE(bytes.length, 8);

  const header = Buffer.alloc(30);
  header.writeUInt32LE(0x04034b50);
  header.writeUInt16LE(20, 4);
  header.writeUInt16LE(flags, 6);
  header.writeUInt16LE(method, 8);
  if (!(flags & 8)) sizes.copy(header, 14);
  header.writeUInt16LE(local.length, 26);
  const body = Buffer.concat([header, Buffer.from(local), data, flags & 8 ? sizes : Buffer.alloc(0)]);

  const central = Buffer.alloc(46);
  central.writeUInt32LE(0x02014b50);
  central.writeUInt16LE(20, 4);
  header.copy(central, 6, 4, 14);
  sizes.copy(central, 16);
  central.writeUInt16LE(name.length, 28);
  central.writeUInt32LE(attributes, 38);

  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50);
  end.writeUInt16LE(1, 8);
  end.writeUInt16LE(1, 10);
  end.writeUInt32LE(central.length + name.length, 12);
  end.writeUInt32LE(body.length, 16);
  return Buffer.concat([body, central, Buffer.from(name), end]);
}

test('Windows ZIP supports stored, deflated, UTF-8 and streamed members', () => {
  for (const options of [{ method: 0 }, {}, { flags: 0x800 }, { flags: 8 }, { attributes: 0x81ed0000 }]) {
    assert.deepEqual(extractBinary(zip(options), executable), bytes);
  }
});

test('Windows installer verifies the ZIP and caches only postman-g.exe', async t => {
  const cache = fs.mkdtempSync(join(tmpdir(), 'postman zip '));
  const original = global.fetch;
  t.after(() => {
    global.fetch = original;
    fs.rmSync(cache, { recursive: true, force: true });
  });
  const archive = 'postman-g-windows-x86_64.zip';
  const data = zip();
  const sha = createHash('sha256').update(data).digest('hex');
  const base = `https://github.com/847850277/postman-gpui/releases/download/v${version}/`;
  global.fetch = async url => {
    if (url.href === base + archive) return new Response(data);
    assert.equal(url.href, base + 'SHA256SUMS');
    return new Response(`${sha} *./${archive}\r\n`);
  };
  const path = await resolveBinary({ POSTMAN_FLOW_MCP_CACHE_DIR: cache }, 'win32', 'x64');
  const directory = join(cache, `v${version}`, 'win32-x64');
  assert.equal(path, join(directory, executable));
  assert.deepEqual(fs.readdirSync(directory), [executable]);
  assert.deepEqual(fs.readFileSync(path), bytes);
});

test('Windows ZIP rejects unsafe or conflicting paths, links, encryption, bad CRC and wrong counts', () => {
  const multiple = zip();
  multiple.writeUInt16LE(2, multiple.length - 12);
  for (const data of [
    multiple, zip().subarray(0, 42), zip({ name: '../postman-g.exe' }), zip({ name: 'C:\\postman-g.exe' }),
    zip({ local: '..\\postman-g.exe' }), zip({ attributes: 0xa1ff0000 }), zip({ attributes: 0x400 }),
    zip({ attributes: 0x10 }), zip({ flags: 1 }), zip({ method: 12 }), zip({ crc: 0 }),
  ]) {
    assert.throws(() => extractBinary(data, executable), /regular file/);
  }
});
