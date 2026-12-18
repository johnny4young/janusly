import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { test } from 'node:test';

const SCRIPT = await readFile(resolve(import.meta.dirname, '../public/scripts/waitlist.js'), 'utf8');

type Listener = (event: object) => void;

// Just enough DOM for waitlist.js: the elements it queries, their attributes and listeners.
function fakeElement(attrs: Record<string, string> = {}) {
  const listeners: Record<string, Listener[]> = {};
  return {
    attrs,
    hidden: true,
    disabled: false,
    textContent: '',
    value: '',
    checked: false,
    validity: { valid: true },
    getAttribute: (name: string) => attrs[name] ?? null,
    setAttribute: (name: string, value: unknown) => {
      attrs[name] = String(value);
    },
    removeAttribute: (name: string) => {
      delete attrs[name];
    },
    addEventListener: (type: string, fn: Listener) => {
      (listeners[type] ??= []).push(fn);
    },
    dispatch(type: string) {
      for (const fn of listeners[type] ?? []) fn({ preventDefault() {} });
    },
    appendChild(child: { textContent: string }) {
      this.textContent += child.textContent;
    },
    remove() {},
    focus() {},
  };
}

function mountWaitlist({ turnstileLoaded }: { turnstileLoaded: boolean }) {
  const email = fakeElement({ 'data-error': 'waitlist-email-error' });
  const submit = fakeElement();
  submit.disabled = true;
  const status = fakeElement();
  const slot = fakeElement();
  const form = fakeElement({
    'data-endpoint': 'https://updates.example/api/subscribe',
    'data-product': 'janusly',
    'data-lang': 'en',
    'data-source': 'waitlist',
    'data-rss-url': '/rss.xml',
    'data-turnstile-site-key': 'site-key',
    'data-msg-challenge-pending': 'pending',
    'data-msg-challenge-error': 'challenge error',
    'data-msg-success': 'success',
  });
  const parts: Record<string, unknown> = {
    'input[name="email"]': email,
    '[data-waitlist-submit]': submit,
    '[data-waitlist-status]': status,
    '[data-turnstile-slot]': slot,
  };
  Object.assign(form, { querySelector: (selector: string) => parts[selector] ?? null });

  const widgets: Array<Record<string, (token?: string) => void>> = [];
  const turnstile = {
    render: (_slot: unknown, options: Record<string, (token?: string) => void>) => {
      widgets.push(options);
      return widgets.length - 1;
    },
    reset() {},
  };
  const window: { turnstile?: typeof turnstile } = turnstileLoaded ? { turnstile } : {};
  const scripts: ReturnType<typeof fakeElement>[] = [];
  const document = {
    documentElement: { dataset: {} },
    head: { appendChild: (script: ReturnType<typeof fakeElement>) => scripts.push(script) },
    querySelector: () => null,
    querySelectorAll: () => [form],
    getElementById: () => null,
    createElement: () => fakeElement(),
    createTextNode: (text: string) => ({ textContent: text }),
  };
  const requests: Array<Record<string, unknown>> = [];
  const fetch = async (_url: string, init: { body: string }) => {
    requests.push(JSON.parse(init.body));
    return { ok: true, status: 200, json: async () => ({ ok: true, status: 'check_email' }) };
  };

  new Function('window', 'document', 'fetch', SCRIPT)(window, document, fetch);
  return { email, submit, status, form, widgets, scripts, requests, install: () => (window.turnstile = turnstile) };
}

const flush = () => new Promise((done) => setImmediate(done));

test('the submit button only enables once the script owns submission', () => {
  const { submit } = mountWaitlist({ turnstileLoaded: true });
  assert.equal(submit.disabled, false);
});

test('a Turnstile error clears once the widget recovers with a token', async () => {
  const { email, form, widgets, status, requests } = mountWaitlist({ turnstileLoaded: true });
  form.dispatch('focusin');
  await flush();
  widgets[0]['error-callback']();
  widgets[0].callback('token-after-retry');

  email.value = 'person@example.com';
  form.dispatch('submit');
  await flush();

  assert.equal(requests.length, 1);
  assert.equal(requests[0].turnstileToken, 'token-after-retry');
  assert.equal(status.textContent, 'success');
});

test('a failed Turnstile script load is retried on the next submit', async () => {
  const { email, form, widgets, scripts, requests, install } = mountWaitlist({ turnstileLoaded: false });
  form.dispatch('focusin');
  scripts[0].dispatch('error');
  await flush();

  email.value = 'person@example.com';
  form.dispatch('submit');
  assert.equal(scripts.length, 2, 'submit must request the Turnstile script again');

  install();
  scripts[1].dispatch('load');
  await flush();
  widgets[0].callback('token');
  form.dispatch('submit');
  await flush();

  assert.equal(requests.length, 1);
});
