'use strict';

const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const test = require('node:test');
const { setTimeout: delay } = require('node:timers/promises');

const launcher = require.resolve('../bin/postman-flow-mcp');
const input = '{"jsonrpc":"2.0","id":1,"method":"initialize"}\n';

function launch(t, script, args = [], env = {}) {
  const cwd = fs.mkdtempSync(join(tmpdir(), 'postman flow '));
  t.after(() => fs.rmSync(cwd, { recursive: true, force: true }));
  // Node as the binary executes the "mcp" script only if argv[0] is correct.
  fs.writeFileSync(join(cwd, 'mcp'), script);
  fs.writeFileSync(join(cwd, 'in'), input);
  const stdio = ['in', 'out', 'err'].map((file, i) => fs.openSync(join(cwd, file), i ? 'w' : 'r'));
  const child = spawn(process.execPath, [launcher, ...args], {
    cwd, stdio, timeout: 10000, killSignal: 'SIGKILL',
    env: {
      ...process.env,
      POSTMAN_FLOW_MCP_BINARY: process.execPath,
      POSTMAN_FLOW_MCP_BASE_URL: 'file:///never-download',
      POSTMAN_FLOW_MCP_CACHE_DIR: join(cwd, 'cache'),
      ...env,
    },
  });
  stdio.forEach(fd => fs.closeSync(fd));
  const result = once(child, 'exit').then(([code, signal]) => ({
    code, signal,
    stdout: fs.readFileSync(join(cwd, 'out'), 'utf8'),
    stderr: fs.readFileSync(join(cwd, 'err'), 'utf8'),
  }));
  return { child, cwd, result };
}

test('binary override bypasses downloads and relays stdio, literal arguments and exit code', async t => {
  const args = ['--root', 'a path with spaces/测试', '--policy', '$host & policy', '--disable-run'];
  const { cwd, result } = launch(t, `
    const fs = require('node:fs');
    fs.writeFileSync('args', JSON.stringify(process.argv.slice(2)));
    process.stdout.write(fs.readFileSync(0));
    process.stderr.write('CLI diagnostic');
    process.exitCode = 37;
  `, args);
  assert.deepEqual(await result, { code: 37, signal: null, stdout: input, stderr: 'CLI diagnostic' });
  assert.deepEqual(JSON.parse(fs.readFileSync(join(cwd, 'args'))), args);
  assert.equal(fs.existsSync(join(cwd, 'cache')), false);
});

test('a silent CLI leaves stdout and stderr empty', async t => {
  assert.deepEqual(await launch(t, '').result, { code: 0, signal: null, stdout: '', stderr: '' });
});

test('failed spawn and invalid download settings only write stderr', async t => {
  for (const [binary, reason] of [['./missing-file', /ENOENT/], ['', /POSTMAN_FLOW_MCP_BASE_URL/]]) {
    const { code, stdout, stderr } = await launch(t, '', [], { POSTMAN_FLOW_MCP_BINARY: binary }).result;
    assert.notEqual(code, 0);
    assert.equal(stdout, '');
    assert.match(stderr, reason);
  }
});

for (const signal of ['SIGINT', 'SIGTERM']) {
  test(`forwards ${signal} and waits for the child to exit`, { skip: process.platform === 'win32' }, async t => {
    const { child, cwd, result } = launch(t, `
      const timer = setTimeout(() => process.exit(99), 5000);
      process.on('${signal}', () => { clearTimeout(timer); process.exitCode = 42; });
      require('node:fs').writeFileSync('ready', '');
    `);
    while (!fs.existsSync(join(cwd, 'ready')) && child.exitCode === null && !child.signalCode) await delay(10);
    child.kill(signal);
    assert.deepEqual(await result, { code: 42, signal: null, stdout: '', stderr: '' });
  });
}
