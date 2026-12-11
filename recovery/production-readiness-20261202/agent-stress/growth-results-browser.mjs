import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';

const requireUi = createRequire(new URL('../../../ui/command-center/package.json', import.meta.url));
const { chromium } = requireUi('playwright');
const fixture = JSON.parse(readFileSync(0, 'utf8'));
const browser = await chromium.launch({ executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH || chromium.executablePath(), headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 }, reducedMotion: 'reduce' });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.route('**/*', (route) => {
    const url = new URL(route.request().url());
    return url.origin === fixture.origin || !['http:', 'https:'].includes(url.protocol)
      ? route.continue() : route.abort();
  });
  await page.goto(fixture.origin + '/ui/#claim=' + fixture.claim);
  await page.getByRole('button', { name: /^Grow\b/ }).first().click();
  await page.getByRole('combobox', { name: 'Select project' }).selectOption(fixture.project);
  await page.getByRole('tab', { name: 'Results', exact: true }).click();
  const result = page.getByTestId('history-helped').filter({ hasText: fixture.title });
  await result.waitFor();
  const text = await result.innerText();
  assert.match(text, /\+60% at 28d/);
  await page.getByTestId('measure-now-button').click();
  const status = page.getByTestId('measure-now-status');
  await status.filter({ hasText: /judged 0 windows/i }).waitFor();
  assert.deepEqual(errors, []);
  process.stdout.write(JSON.stringify({ resultText: text, repeatMeasurement: await status.innerText(), pageErrors: errors }));
} finally {
  await browser.close();
}
