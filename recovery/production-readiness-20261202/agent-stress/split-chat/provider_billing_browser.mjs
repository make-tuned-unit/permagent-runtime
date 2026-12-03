import { fileURLToPath, pathToFileURL } from 'node:url';
import { dirname, resolve } from 'node:path';

const input = await new Promise((resolveInput, reject) => {
  let data = '';
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', chunk => { data += chunk; });
  process.stdin.on('end', () => {
    try { resolveInput(JSON.parse(data)); } catch (error) { reject(error); }
  });
});
const { chromium } = await import(pathToFileURL(resolve(
  dirname(fileURLToPath(import.meta.url)),
  '../../../../ui/command-center/node_modules/playwright/index.mjs',
)).href);
const browser = await chromium.launch({
  headless: true,
  executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  args: ['--disable-background-networking', '--disable-component-update', '--disable-sync'],
});
try {
  const context = await browser.newContext();
  const page = await context.newPage();
  await page.route('**/*', async route => {
    const url = new URL(route.request().url());
    const local = ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname);
    if (local || ['data:', 'blob:'].includes(url.protocol)) return route.continue();
    return route.abort('blockedbyclient');
  });
  page.on('pageerror', error => console.error(`pageerror: ${error.message}`));

  const pairedUrl = new URL(input.appUrl);
  pairedUrl.hash = `token=${encodeURIComponent(input.token)}`;
  await page.goto(pairedUrl.toString(), { waitUntil: 'domcontentloaded', timeout: 30_000 });
  await page.waitForTimeout(2500);
  if (await page.getByRole('button', { name: 'Settings', exact: true }).count() === 0) {
    await page.screenshot({ path: input.debugScreenshot, fullPage: true });
    console.error(`UI debug URL=${page.url()} title=${await page.title()}`);
    console.error(`UI body=${(await page.locator('body').innerText()).slice(0, 1200)}`);
    throw new Error('Settings navigation did not appear in the app shell');
  }
  await page.getByRole('button', { name: 'Settings', exact: true }).click({ timeout: 30_000 });
  await page.getByRole('button', { name: 'API keys', exact: true }).click({ timeout: 30_000 });
  await page.getByRole('button', { name: /Add custom provider/i }).click({ timeout: 30_000 });
  await page.getByLabel('Display name').fill(input.displayName);
  await page.getByLabel('Billing classification').selectOption('local_free');
  await page.getByLabel('API URL').fill(input.apiUrl);
  await page.getByLabel('Requires API key').uncheck();
  await page.getByLabel('Models').fill('billing_fixture');

  const createRequestPromise = page.waitForRequest(request =>
    request.method() === 'POST' && new URL(request.url()).pathname === '/config/custom-providers',
    { timeout: 60_000 },
  );
  const createResponsePromise = page.waitForResponse(response =>
    response.request().method() === 'POST'
      && new URL(response.url()).pathname === '/config/custom-providers',
    { timeout: 60_000 },
  );
  await page.getByRole('button', { name: 'Create & test', exact: true }).click();
  const [createRequest, createResponse] = await Promise.all([createRequestPromise, createResponsePromise]);
  const requestPayload = createRequest.postDataJSON();
  const responsePayload = await createResponse.json();
  await page.getByText(/was created and is ready to use/i).waitFor({ timeout: 15_000 });

  if (requestPayload.cost_tier !== 'local_free') {
    throw new Error(`provider form sent cost_tier=${String(requestPayload.cost_tier)}`);
  }
  if (requestPayload.api_url !== input.apiUrl || requestPayload.requires_auth !== false) {
    throw new Error('provider form payload did not match the loopback fixture settings');
  }
  if (!responsePayload.provider_name) throw new Error('create route returned no provider id');
  console.log(JSON.stringify({
    result: 'passed',
    interaction: 'Settings → API keys → Add custom provider → Create & test',
    submittedTier: requestPayload.cost_tier,
    endpointHost: new URL(requestPayload.api_url).hostname,
    requiresAuth: requestPayload.requires_auth,
    providerId: responsePayload.provider_name,
    readyMessageShown: true,
    externalBrowserRequestsBlocked: true,
  }));
  await context.close();
} finally {
  await browser.close();
}
