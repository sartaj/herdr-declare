// Signs a Google account into the guest's Chrome over its debugging port. Secrets are read here, from the
// guest's own gopass (passphrase in ~/.herdr-vm/age.pass), and only the final URL path is ever printed.
// Usage: node login-google.mjs <gopass prefix> <user secret> <password secret> <cdp port>
// Exit 0: signed in. Exit 3: still waiting on a challenge. Exit 2: failed.
import { chromium } from 'playwright-core';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';

const [prefix, userName, passName, port] = process.argv.slice(2);
const AGE = readFileSync(process.env.HOME + '/.herdr-vm/age.pass', 'utf8').trim();
const get = (n) => execFileSync('gopass', ['show', '-o', `${prefix}/${n}`], { encoding: 'utf8', env: { ...process.env, GOPASS_AGE_PASSWORD: AGE } }).trim();
const path = (p) => p.url().split('?')[0];

const b = await chromium.connectOverCDP(`http://127.0.0.1:${port}`);
try {
  const ctx = b.contexts()[0];
  const p = await ctx.newPage();
  const signedIn = async () => {
    await p.goto('https://myaccount.google.com/', { waitUntil: 'domcontentloaded' }).catch(() => {});
    await p.waitForTimeout(2000);
    return new URL(p.url()).hostname === 'myaccount.google.com';
  };
  if (await signedIn()) {
    console.log('already signed in');
    process.exit(0);
  }
  await p.goto('https://accounts.google.com/signin', { waitUntil: 'domcontentloaded' });
  const u = p.locator('input[name=identifier]');
  if (await u.isVisible().catch(() => false)) {
    await u.fill(get(userName));
    await p.keyboard.press('Enter');
    await p.waitForTimeout(5000);
  }
  const pw = p.locator('input[name=Passwd]:visible');
  if (await pw.count()) {
    await pw.first().fill(get(passName));
    await p.keyboard.press('Enter');
    await p.waitForTimeout(6000);
  }
  console.log('url:', path(p));
  if (p.url().includes('/challenge/')) {
    console.log('approve the sign-in on your phone');
    const end = Date.now() + 180000;
    while (Date.now() < end && p.url().includes('/challenge/')) await p.waitForTimeout(3000);
    console.log('url:', path(p));
    if (p.url().includes('/challenge/')) process.exit(3);
  }
  process.exit((await signedIn()) ? 0 : 2);
} catch (e) {
  console.log('failed:', String(e.message || e).split('\n')[0].replace(/\S{20,}/g, '***'));
  process.exit(2);
} finally {
  await b.close().catch(() => {});
}
