// Print the Play app-signing certificate of the latest bundle (downloads its universal APK).
import { readFileSync, writeFileSync } from 'node:fs';
import { createSign } from 'node:crypto';
import { homedir } from 'node:os';
import { join } from 'node:path';
const PKG = 'com.hopollo.planetdesk';
const API = `https://androidpublisher.googleapis.com/androidpublisher/v3/applications/${PKG}`;
const key = JSON.parse(readFileSync(join(homedir(), '.ssh', 'play-uploader.json'), 'utf8'));
const b64 = (o) => Buffer.from(JSON.stringify(o)).toString('base64url');
const now = Math.floor(Date.now() / 1000);
const body = b64({ alg: 'RS256', typ: 'JWT' }) + '.' + b64({ iss: key.client_email, scope: 'https://www.googleapis.com/auth/androidpublisher', aud: key.token_uri, iat: now, exp: now + 3600 });
const sig = createSign('RSA-SHA256').update(body).sign(key.private_key, 'base64url');
const tok = (await (await fetch(key.token_uri, { method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' }, body: `grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=${body}.${sig}` })).json()).access_token;
const h = { authorization: 'Bearer ' + tok };
const vc = process.argv[2] || '6';
const list = await (await fetch(`${API}/generatedApks/${vc}`, { headers: h })).json();
const g = list.generatedApks?.[0];
if (!g) { console.log(JSON.stringify(list)); process.exit(1); }
console.log('certSha256', g.certificateSha256Hash);
const id = g.generatedUniversalApk?.downloadId;
const r = await fetch(`${API}/generatedApks/${vc}/downloads/${encodeURIComponent(id)}:download?alt=media`, { headers: h });
writeFileSync(process.argv[3] || 'universal.apk', Buffer.from(await r.arrayBuffer()));
console.log('saved', r.status);
