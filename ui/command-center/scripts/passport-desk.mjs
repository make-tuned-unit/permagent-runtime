// Offline attended proofing pilot. Keep this program, its private directory
// and the human verification process separate from agent-controlled machines.
import { mkdirSync, lstatSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve, join, isAbsolute } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { inspectRequest, issueChallenge, passportPayload, point, PROOF_WINDOW, STATUS_WINDOW } from '../src/services/agentPassport.ts';
import { fingerprintPublicJwk, signGroupPayload } from '../src/services/verifiedAgentGroup.ts';

process.umask(0o077);
const [command, id, confirmation, extra] = process.argv.slice(2);
const dir = process.env.PASSPORT_DESK_HOME;
const read = async () => {
  let input = '';
  process.stdin.setEncoding('utf8');
  for await (const part of process.stdin) {
    input += part;
    if (input.length > 4098) throw Error('Request too large.');
  }
  return input.trim();
};
async function run() {
  if (!dir || !isAbsolute(dir) || resolve(dir).startsWith(resolve(import.meta.dirname, '..') + '/')) {
    throw Error('Set PASSPORT_DESK_HOME to an absolute private directory outside the app.');
  }
  const path = join(dir, 'signing.jwk');
  if (command === 'init') {
    mkdirSync(dir, { mode: 0o700 });
    const keys = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
    writeFileSync(path, JSON.stringify(await crypto.subtle.exportKey('jwk', keys.privateKey)), { mode: 0o600, flag: 'wx' });
  }
  const info = lstatSync(dir);
  if (!info.isDirectory() || (info.mode & 0o077) || info.uid !== process.getuid())
    throw Error('Use a private directory owned by the operator.');
  const keyInfo = lstatSync(path);
  if (!keyInfo.isFile() || (keyInfo.mode & 0o077) || keyInfo.uid !== process.getuid()) throw Error('Unsafe signing key file.');
  const jwk = JSON.parse(readFileSync(path, 'utf8'));
  const key = await crypto.subtle.importKey('jwk', jwk, { name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign']);
  const publicKey = { kty: jwk.kty, crv: jwk.crv, x: jwk.x, y: jwk.y };
  const issuer = point(publicKey);
  const pin = await fingerprintPublicJwk(publicKey);
  const dbPath = join(dir, 'registry.sqlite');
  if (command !== 'init' && !lstatSync(dbPath).isFile()) throw Error('Missing issuer registry.');
  const db = new DatabaseSync(dbPath);
  try {
    if (command === 'init') {
      db.exec(`CREATE TABLE authority(pin TEXT PRIMARY KEY);
        CREATE TABLE passports(id TEXT PRIMARY KEY, nonce TEXT UNIQUE, account TEXT, accepted TEXT,
          claims TEXT, revoked INTEGER DEFAULT 0);
        CREATE TABLE events(id TEXT, action TEXT, at INTEGER);`);
      db.prepare('INSERT INTO authority VALUES(?)').run(pin);
      return { pin };
    }
    if (db.prepare('SELECT pin FROM authority').get()?.pin !== pin) throw Error('Wrong issuer registry.');
    if (command === 'pin') return { pin };
    if (command === 'challenge') return issueChallenge(issuer, key);
    const input = command === 'inspect' || command === 'issue' ? await read() : '';
    db.exec('BEGIN IMMEDIATE');
    const now = Date.now();
    // Private account inventory stays at the desk. Freezing the account
    // invalidates every credential and prevents a second mint on that account.
    db.exec('CREATE TABLE IF NOT EXISTS frozen(account TEXT PRIMARY KEY, at INTEGER)');
    if ((command === 'inventory' || command === 'freeze') && id) {
      const rows = db.prepare('SELECT id,revoked,claims FROM passports WHERE account=?').all(id);
      if (!rows.length) throw Error('Unknown account.');
      if (command === 'freeze') {
        if (confirmation !== '--withdraw-all') throw Error('Confirm with --withdraw-all.');
        db.prepare('INSERT OR IGNORE INTO frozen VALUES(?,?)').run(id, now);
        const record = db.prepare('INSERT INTO events VALUES(?,?,?)');
        for (const row of rows) if (!row.revoked) record.run(row.id, 'freeze', now);
        db.prepare('UPDATE passports SET revoked=1 WHERE account=?').run(id);
      }
      const frozen = Boolean(db.prepare('SELECT 1 FROM frozen WHERE account=?').get(id));
      db.exec('COMMIT');
      return { frozen, passports: rows.map(row => {
        const { agentId, deviceKeyId, groupId, checkedAt } = JSON.parse(row.claims);
        return { id: row.id, agentId, deviceKeyId, groupId, checkedAt, revoked: frozen || Boolean(row.revoked) };
      }) };
    }
    let claims;
    if (command === 'inspect' || command === 'issue') {
      const { target, nonce, requestDigest } = await inspectRequest(input, pin, now);
      if (db.prepare('SELECT id FROM passports WHERE nonce=?').get(nonce)) throw Error('Challenge already used.');
      if (command === 'inspect') {
        return { ...target, requestDigest, instructions: 'Match the person to validated evidence and your private account record. Watch them accept on their own screen and compare the entire digest.' };
      }
      if (!/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(id ?? '')
        || requestDigest !== confirmation || extra !== '--witnessed-in-person')
        throw Error('Issue requires a private account UUID, exact witnessed digest and --witnessed-in-person.');
      if (db.prepare('SELECT 1 FROM frozen WHERE account=?').get(id)) throw Error('Account frozen.');
      claims = { type: 'permagent-attended-passport-v1', id: crypto.randomUUID(), issuerKeyId: pin,
        ...target, requestDigest, checkedAt: now, issuedAt: now, expiresAt: now + STATUS_WINDOW, status: 'current' };
      db.prepare('INSERT INTO passports(id,nonce,account,accepted,claims) VALUES(?,?,?,?,?)')
        .run(claims.id, nonce, id, JSON.stringify(JSON.parse(input)), JSON.stringify(claims));
    } else if (['refresh','revoke','lookup'].includes(command) && id) {
      const row = db.prepare('SELECT * FROM passports WHERE id=?').get(id);
      if (!row) throw Error('Unknown passport.');
      if (command === 'lookup') return { account: row.account, revoked: Boolean(row.revoked),
        history: db.prepare('SELECT action,at FROM events WHERE id=? ORDER BY rowid').all(id) };
      claims = JSON.parse(row.claims);
      if (now < claims.checkedAt || now >= claims.checkedAt + PROOF_WINDOW) throw Error('Outside proof window. Repeat the in-person check.');
      if (command === 'revoke') db.prepare('UPDATE passports SET revoked=1 WHERE id=?').run(id);
      if (row.revoked || command === 'revoke') claims.status = 'revoked';
      claims.issuedAt = now;
      claims.expiresAt = Math.min(now + STATUS_WINDOW, claims.checkedAt + PROOF_WINDOW);
    } else throw Error('Choose init, pin, challenge, inspect, issue, refresh, revoke, inventory, freeze or lookup.');
    const signature = await signGroupPayload(key, passportPayload(claims));
    db.prepare('INSERT INTO events VALUES(?,?,?)').run(claims.id, command, now);
    db.exec('COMMIT');
    return { issuer, claims, signature };
  } finally { db.close(); }
}

try { console.log(JSON.stringify(await run())); }
catch (error) {
  console.error(error instanceof SyntaxError ? 'Invalid data.' : error.message);
  process.exitCode = 1;
}
