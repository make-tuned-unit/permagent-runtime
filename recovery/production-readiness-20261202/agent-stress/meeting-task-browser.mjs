import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';

const requireUi = createRequire(new URL('../../../ui/command-center/package.json', import.meta.url));
const { chromium } = requireUi('playwright');
const fixture = JSON.parse(readFileSync(0, 'utf8'));
const origin = new URL(fixture.origin);
assert.equal(origin.protocol, 'http:');
assert.equal(origin.hostname, '127.0.0.1');
assert.ok(origin.port && !['3001', '3002'].includes(origin.port));
const browser = await chromium.launch({
  executablePath: process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true, args: ['--disable-background-networking', '--disable-component-update'],
});
const page = await browser.newPage({ viewport: { width: 1360, height: 950 }, reducedMotion: 'reduce' });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
await page.route('**/*', route => {
  const url = new URL(route.request().url());
  return url.origin === origin.origin || ['data:', 'blob:'].includes(url.protocol)
    ? route.continue() : route.abort();
});
try {
  await page.goto(origin.origin + '/ui/#claim=' + fixture.claim);
  await page.getByTestId('meetings-library-rail').click({ timeout: 30000 });
  await page.getByRole('link', { name: new RegExp(fixture.meetingTitle.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')) }).click();
  await page.getByRole('heading', { name: fixture.meetingTitle, exact: true }).waitFor();
  const task = page.getByRole('button', { name: fixture.cardTitle, exact: true });
  await task.waitFor();
  const detailPath = '/api/projects/' + encodeURIComponent(fixture.projectId) + '/cards/' + encodeURIComponent(fixture.cardId);
  await task.click();
  const linked = page.getByRole('button', { name: 'Open card ' + fixture.cardTitle, exact: true });
  await linked.waitFor();
  await linked.getByTestId('card-menu-' + fixture.cardId).waitFor({ state: 'attached' });
  await page.waitForFunction(title => [...document.querySelectorAll('[aria-label]')].some(el =>
    el.getAttribute('aria-label') === 'Open card ' + title && /0(?:px)? 0(?:px)? 0(?:px)? 3px/.test(getComputedStyle(el).boxShadow)), fixture.cardTitle,
    { timeout: 2500 });
  const [response] = await Promise.all([
    page.waitForResponse(r => new URL(r.url()).pathname === detailPath && r.request().method() === 'GET'),
    linked.click(),
  ]);
  assert.equal(response.status(), 200);
  const card = await response.json();
  assert.equal(card.id, fixture.cardId);
  assert.equal(card.title, fixture.cardTitle);
  assert.equal(card.metadataJson.source_note_id, fixture.noteId);
  assert.equal(card.metadataJson.source_recording_id, fixture.recordingId);
  const dialog = page.getByRole('dialog');
  await dialog.waitFor();
  assert.ok((await dialog.innerText()).includes(card.title));
  await dialog.getByRole('button', { name: 'Edit card' }).waitFor();
  assert.deepEqual(errors, []);
  console.log(JSON.stringify({ passed: true, meetingTitle: fixture.meetingTitle, clickedTitle: fixture.cardTitle, firstClick: 'Opened project Kanban and highlighted matching card', detailAction: 'Clicked highlighted Board card',
    fetchedCardId: card.id, renderedCardTitle: card.title, sourceNoteId: card.metadataJson.source_note_id,
    sourceRecordingId: card.metadataJson.source_recording_id, detailPath, pageErrors: errors }));
} catch (error) {
  console.error(String(error.message).split('\n')[0].replace(/#claim=[a-z0-9]+/gi, '[redacted]'));
  console.error((await page.locator('body').innerText()).slice(0, 2200));
  process.exitCode = 1;
} finally {
  await browser.close();
}
