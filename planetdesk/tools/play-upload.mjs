// Upload an AAB to a Google Play testing track. No dependencies (Node 18+).
// Usage: node tools/play-upload.mjs <file.aab> [track=alpha] [--notes "text"]
//        node tools/play-upload.mjs --list-tracks
//        node tools/play-upload.mjs --fix-notes [track=alpha] --notes "text"  (no new build)
// Key: %USERPROFILE%\.ssh\play-uploader.json (or PLAY_KEY env var).
import { readFileSync } from 'node:fs';
import { createSign } from 'node:crypto';
import { homedir } from 'node:os';
import { join } from 'node:path';

const PKG = 'com.hopollo.planetdesk';
const API = `https://androidpublisher.googleapis.com/androidpublisher/v3/applications/${PKG}`;
const UPLOAD = `https://androidpublisher.googleapis.com/upload/androidpublisher/v3/applications/${PKG}`;
const key = JSON.parse(readFileSync(process.env.PLAY_KEY || join(homedir(), '.ssh', 'play-uploader.json'), 'utf8'));

const b64 = (o) => Buffer.from(typeof o === 'string' ? o : JSON.stringify(o)).toString('base64url');
async function token() {
  const now = Math.floor(Date.now() / 1000);
  const body = b64({ alg: 'RS256', typ: 'JWT' }) + '.' + b64({
    iss: key.client_email, scope: 'https://www.googleapis.com/auth/androidpublisher',
    aud: key.token_uri, iat: now, exp: now + 3600,
  });
  const sig = createSign('RSA-SHA256').update(body).sign(key.private_key, 'base64url');
  const r = await fetch(key.token_uri, {
    method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' },
    body: `grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=${body}.${sig}`,
  });
  const j = await r.json();
  if (!j.access_token) throw new Error('auth failed: ' + JSON.stringify(j));
  return j.access_token;
}

const auth = { authorization: 'Bearer ' + await token() };
async function call(method, url, body, type = 'application/json') {
  const r = await fetch(url, { method, headers: { ...auth, 'content-type': type }, body });
  const t = await r.text();
  if (!r.ok) throw new Error(`${method} ${url} -> ${r.status}\n${t}`);
  return t ? JSON.parse(t) : {};
}

const args = process.argv.slice(2);
const edit = await call('POST', `${API}/edits`, '{}');
const E = `${API}/edits/${edit.id}`;
try {
  if (args[0] === '--list-tracks') {
    const { tracks } = await call('GET', `${E}/tracks`);
    for (const t of tracks) console.log(t.track, JSON.stringify(t.releases?.map(r => [r.name, r.status, r.versionCodes])));
  } else if (args[0] === '--fix-notes') {
    const ni = args.indexOf('--notes');
    const text = ni >= 0 ? args[ni + 1] : null;
    if (!text) throw new Error('--fix-notes needs --notes "text"');
    const track = args[1] !== '--notes' ? args[1] : 'alpha';
    const now = await call('GET', `${E}/tracks/${track}`);
    if (now.releases?.length !== 1) throw new Error(`expected one release on "${track}"`);
    now.releases[0].releaseNotes = [{ language: 'en-US', text }];
    const saved = await call('PUT', `${E}/tracks/${track}`, JSON.stringify({ track, releases: now.releases }));
    await call('POST', `${E}:commit`);
    console.log(`committed notes on "${track}"`, JSON.stringify(saved.releases));
  } else {
    const [file, track = 'alpha'] = args.filter((a, i) => !a.startsWith('--') && args[i - 1] !== '--notes');
    const ni = args.indexOf('--notes');
    const notes = ni >= 0 ? args[ni + 1] : null;
    console.log('uploading', file, '...');
    const b = await call('POST', `${UPLOAD}/edits/${edit.id}/bundles?uploadType=media`, readFileSync(file), 'application/octet-stream');
    console.log('versionCode', b.versionCode);
    const release = { versionCodes: [String(b.versionCode)], status: 'completed' };
    if (notes) release.releaseNotes = [{ language: 'en-US', text: notes }];
    await call('PUT', `${E}/tracks/${track}`, JSON.stringify({ track, releases: [release] }));
    await call('POST', `${E}:commit`);
    console.log(`committed versionCode ${b.versionCode} to track "${track}"`);
  }
} finally {
  if (args[0] === '--list-tracks') await call('DELETE', E).catch(() => {});
}
