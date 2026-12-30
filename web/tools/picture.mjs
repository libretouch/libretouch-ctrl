// Photographs the demo's start page as on a phone, with Firefox:
//   node tools/picture.mjs dist-demo picture.png [#/presets]
import { spawn } from 'node:child_process';
import { readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { extname, join, normalize } from 'node:path';

const [directory, output, screen = '#/'] = process.argv.slice(2);
const DRIVER = 'http://127.0.0.1:4567';
const [width, height] = [390, 780];
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml' };
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const server = createServer(async (request, response) => {
  const path = normalize(new URL(request.url, 'http://localhost').pathname);
  if (path === '/phone') {
    response.setHeader('Content-Type', 'text/html');
    // In a frame, because a browser's window cannot be as narrow as a phone.
    response.end(`<body style="margin:0"><iframe src="/index.html${screen}" width="${width}" height="${height}" style="border:0;display:block">`);
    return;
  }
  try {
    const body = await readFile(join(directory, path));
    response.setHeader('Content-Type', types[extname(path)] ?? 'text/plain');
    response.end(body);
  } catch {
    response.writeHead(404).end();
  }
});
await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));

const driver = spawn('geckodriver', ['--port', new URL(DRIVER).port], { stdio: 'ignore' });
const failed = new Promise((_, reject) => driver.on('error', reject));

async function call(method, path, body) {
  const response = await fetch(DRIVER + path, {
    method,
    headers: { 'Content-Type': 'application/json' },
    body: body && JSON.stringify(body),
    signal: AbortSignal.timeout(60_000),
  });
  const { value } = await response.json();
  if (!response.ok) throw new Error(`${path}: ${value.message}`);
  return value;
}

async function photograph() {
  for (let attempt = 0; ; attempt++) {
    try {
      await call('GET', '/status');
      break;
    } catch (error) {
      if (attempt === 40) throw error;
      await wait(250);
    }
  }
  const prefs = { 'ui.systemUsesDarkTheme': 1, 'layout.css.devPixelsPerPx': '2.0' };
  const options = { args: ['-headless', '--width=1200', '--height=1800'], prefs };
  const { sessionId } = await call('POST', '/session', {
    capabilities: { alwaysMatch: { 'moz:firefoxOptions': options } },
  });
  const session = `/session/${sessionId}`;
  try {
    await call('POST', `${session}/url`, { url: `http://127.0.0.1:${server.address().port}/phone` });
    const script = `const page = document.querySelector('iframe').contentDocument;
      const pictures = [...page.querySelectorAll('main img')];
      return pictures.length > 0 && pictures.every((picture) => picture.complete && picture.naturalWidth > 0);`;
    for (let attempt = 0; !(await call('POST', `${session}/execute/sync`, { script, args: [] })); attempt++) {
      if (attempt === 40) throw new Error('the page shows no cover');
      await wait(250);
    }
    await wait(500);
    const [frame] = Object.values(await call('POST', `${session}/element`, { using: 'css selector', value: 'iframe' }));
    await writeFile(output, Buffer.from(await call('GET', `${session}/element/${frame}/screenshot`), 'base64'));
  } finally {
    await call('DELETE', session);
  }
}

try {
  await Promise.race([photograph(), failed]);
} finally {
  driver.kill();
  server.close();
  server.closeAllConnections();
}
