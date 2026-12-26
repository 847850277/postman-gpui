#!/usr/bin/env node
'use strict';

const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { constants } = require('node:os');
const { resolveBinary } = require('../lib/install');

async function main() {
  const binary = await resolveBinary();
  // The CLI owns both ends of the MCP stream, including the very first byte.
  const child = spawn(binary, ['mcp', ...process.argv.slice(2)], { stdio: 'inherit' });
  const interrupt = () => child.kill('SIGINT');
  const terminate = () => child.kill('SIGTERM');
  process.on('SIGINT', interrupt);
  process.on('SIGTERM', terminate);
  try {
    const [code, signal] = await once(child, 'exit');
    process.exitCode = code ?? 128 + constants.signals[signal];
  } finally {
    process.off('SIGINT', interrupt);
    process.off('SIGTERM', terminate);
  }
}

main().catch((error) => {
  console.error('postman-flow-mcp:', error.message);
  process.exitCode = 1;
});
