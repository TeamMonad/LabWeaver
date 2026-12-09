// Runs against dist/oauth.mjs transpiled by `npm test`: credential selection only, no network.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { accessToken, credentialSource } from '../dist/oauth.mjs';

const PAT = 'lwpat_AbC-123_xyz';

test('LABWEAVER_TOKEN selects the personal access token', () => {
  assert.deepEqual(credentialSource({ LABWEAVER_TOKEN: PAT }), { kind: 'personal-token', token: PAT });
});

test('LABWEAVER_CREDENTIALS_FILE alone selects client credentials', () => {
  assert.deepEqual(credentialSource({ LABWEAVER_CREDENTIALS_FILE: '/run/creds.json' }), { kind: 'client-credentials', file: '/run/creds.json' });
});

test('neither variable falls back to the stored device login', () => {
  assert.deepEqual(credentialSource({}), { kind: 'device-login' });
  assert.deepEqual(credentialSource({ LABWEAVER_TOKEN: '', LABWEAVER_CREDENTIALS_FILE: '' }), { kind: 'device-login' });
});

test('both variables is an explicit error', () => {
  assert.throws(() => credentialSource({ LABWEAVER_TOKEN: PAT, LABWEAVER_CREDENTIALS_FILE: '/run/creds.json' }), /either LABWEAVER_TOKEN or LABWEAVER_CREDENTIALS_FILE, not both/);
});

test('a non-PAT value is refused without echoing it', () => {
  assert.throws(() => credentialSource({ LABWEAVER_TOKEN: 'lwpat_' }), /must be a personal access token/);
  for (const value of ['eyJhbGciOi.secret.sig', 'lwpat_has space', 'Bearer lwpat_abc']) {
    assert.throws(() => credentialSource({ LABWEAVER_TOKEN: value }), (error) => {
      assert.match(error.message, /must be a personal access token/);
      assert.ok(!error.message.includes(value));
      return true;
    });
  }
});

test('accessToken returns the PAT as is, even when fresh is requested', async () => {
  const saved = { token: process.env.LABWEAVER_TOKEN, file: process.env.LABWEAVER_CREDENTIALS_FILE };
  try {
    process.env.LABWEAVER_TOKEN = PAT; delete process.env.LABWEAVER_CREDENTIALS_FILE;
    assert.equal(await accessToken(), PAT);
    assert.equal(await accessToken(true), PAT);
    process.env.LABWEAVER_CREDENTIALS_FILE = '/run/creds.json';
    await assert.rejects(accessToken(), /not both/);
  } finally {
    for (const [name, value] of [['LABWEAVER_TOKEN', saved.token], ['LABWEAVER_CREDENTIALS_FILE', saved.file]]) {
      if (value === undefined) delete process.env[name]; else process.env[name] = value;
    }
  }
});
