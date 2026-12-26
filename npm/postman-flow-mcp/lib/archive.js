'use strict';

const { gunzipSync, inflateRawSync } = require('node:zlib');

// Release archives contain a single regular file. Decode only that layout and
// return bytes. No path, permissions or link target from the archive reaches fs.
const maxOutputLength = 256 * 1024 * 1024;

function requireEntry(valid, name) {
  if (!valid) throw new Error(`Invalid release archive: expected one regular file named ${name}`);
}

function tarBinary(archive, name) {
  const tar = gunzipSync(archive, { maxOutputLength });
  const header = tar.subarray(0, 512);
  const field = (start, end) => header.toString('latin1', start, end).replace(/\0+$/, '');
  const filename = field(0, 100);
  const size = field(124, 136).replace(/[\0 ]+$/, '');
  const checksum = field(148, 156).replace(/[\0 ]+$/, '');
  const sum = header.reduce((total, byte, i) => total + (i >= 148 && i < 156 ? 32 : byte), 0);

  // Check the type, linkname and ustar prefix as well as the short name.
  requireEntry((filename === name || filename === `./${name}`) &&
    [0, 48].includes(header[156]) && !field(157, 257) && !field(345, 500) &&
    /^[0-7]+$/.test(checksum) && parseInt(checksum, 8) === sum &&
    /^[0-7]+$/.test(size), name);

  const end = 512 + parseInt(size, 8);
  requireEntry(end > 512 && tar.length % 512 === 0 && tar.length >= end + 1024 &&
    !tar.subarray(end).some(byte => byte !== 0), name);
  return tar.subarray(512, end);
}

// Node 18 has no zlib.crc32. Check the ZIP member independently of the
// SHA-256 covering the whole download.
function crc32(data) {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let entry = i;
    for (let bit = 0; bit < 8; bit++) entry = (entry >>> 1) ^ ((entry & 1) ? 0xedb88320 : 0);
    table[i] = entry;
  }
  let crc = 0xffffffff;
  for (const byte of data) crc = (crc >>> 8) ^ table[(crc ^ byte) & 255];
  return ~crc >>> 0;
}

function zipBinary(zip, name) {
  const u16 = offset => zip.readUInt16LE(offset);
  const u32 = offset => zip.readUInt32LE(offset);
  const end = zip.length - 22;
  // One disk, one central directory record, no archive comment or ZIP64.
  requireEntry(end >= 76 && u32(end) === 0x06054b50 && u32(end + 4) === 0 &&
    u16(end + 8) === 1 && u16(end + 10) === 1 && u16(end + 20) === 0, name);
  const cd = u32(end + 16);
  requireEntry(cd >= 30 && cd + 46 <= end && cd + u32(end + 12) === end &&
    u32(cd) === 0x02014b50 && u16(cd + 34) === 0 && u32(cd + 42) === 0 &&
    cd + 46 + u16(cd + 28) + u16(cd + 30) + u16(cd + 32) === end, name);

  const filename = zip.toString('latin1', cd + 46, cd + 46 + u16(cd + 28));
  const attributes = u32(cd + 38);
  const fileType = (attributes >>> 16) & 0xf000;
  const flags = u16(cd + 8);
  const method = u16(cd + 10);
  const compressed = u32(cd + 20);
  const size = u32(cd + 24);
  // Reject Unix links and special files, DOS directories and reparse points.
  requireEntry((filename === name || filename === `./${name}`) &&
    (fileType === 0 || fileType === 0x8000) && !(attributes & 0x410) &&
    !(flags & ~0x80e) && [0, 8].includes(method) && size > 0 && size <= maxOutputLength, name);

  // The local header must describe the same member. Streaming ZIP writers can
  // put the CRC and sizes in a data descriptor immediately after the payload.
  const start = 30 + u16(26) + u16(28);
  const stop = start + compressed;
  requireEntry(u32(0) === 0x04034b50 && u16(6) === flags && u16(8) === method &&
    zip.toString('latin1', 30, 30 + u16(26)) === filename && stop <= cd, name);
  let sizes = 14;
  if (flags & 8) {
    sizes = cd - 12;
    requireEntry(sizes === stop || (sizes === stop + 4 && u32(stop) === 0x08074b50), name);
  } else {
    requireEntry(stop === cd, name);
  }
  requireEntry(zip.subarray(sizes, sizes + 12).equals(zip.subarray(cd + 16, cd + 28)), name);

  const payload = zip.subarray(start, stop);
  const data = method === 0 ? payload : inflateRawSync(payload, { maxOutputLength: size });
  requireEntry(data.length === size && crc32(data) === u32(cd + 16), name);
  return data;
}

function extractBinary(archive, name) {
  return name === 'postman-g.exe' ? zipBinary(archive, name) : tarBinary(archive, name);
}

module.exports = { extractBinary };
