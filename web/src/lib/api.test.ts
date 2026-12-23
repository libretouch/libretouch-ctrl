import { describe, expect, it } from 'vitest';
import { Api, ApiError, clock } from './api';

function recorder(status: number, body: unknown, contentType = 'application/json') {
  const calls: { url: string; init: RequestInit }[] = [];
  const fetcher = async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init: init ?? {} });
    const text = body === undefined ? null : JSON.stringify(body);
    return new Response(text, { status, headers: { 'Content-Type': contentType } });
  };
  return { api: new Api(fetcher as typeof fetch), calls };
}

describe('Api', () => {
  it('reads without the CSRF header and changes with it', async () => {
    const { api, calls } = recorder(200, { level: 40, muted: false });
    await api.device();
    await api.setVolume({ level: 40 });
    const headers = (i: number) => calls[i].init.headers as Record<string, string>;
    expect(calls[0].url).toBe('/api/v1/device');
    expect(headers(0)['X-Requested-With']).toBeUndefined();
    expect(calls[1].init.method).toBe('PATCH');
    expect(headers(1)['X-Requested-With']).toBe('libretouch');
    expect(calls[1].init.body).toBe('{"level":40}');
    expect(calls[1].init.credentials).toBe('same-origin');
  });

  it('turns problem documents into ApiError', async () => {
    const { api } = recorder(401, { type: 'authentication_required', status: 401 });
    const error = await api.device().catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).type).toBe('authentication_required');
    expect((error as ApiError).unauthenticated).toBe(true);
  });

  it('accepts empty answers', async () => {
    const { api } = recorder(204, undefined);
    await expect(api.transport('next')).resolves.toBeUndefined();
  });

  it('addresses an item within its list', async () => {
    const { api, calls } = recorder(204, undefined);
    await api.removeItem('radio', '/my', 'rb:1/2');
    expect(calls[0].init.method).toBe('DELETE');
    expect(calls[0].url).toBe('/api/v1/sources/radio/items/rb%3A1%2F2?path=%2Fmy');
  });

  it('accepts an empty 202', async () => {
    const { api } = recorder(202, undefined);
    await expect(api.activateSource('radio')).resolves.toBeUndefined();
  });

  it('returns the enrollment a 202 carries', async () => {
    const created = { id: 'abc', code: '123456', expires_in_s: 60 };
    const { api } = recorder(202, created);
    await expect(api.enroll('Laptop')).resolves.toEqual(created);
  });

  it('encodes path and query parts', async () => {
    const { api, calls } = recorder(200, []);
    await api.browse('net radio', 'a/b?c');
    expect(calls[0].url).toBe('/api/v1/sources/net%20radio/items?path=a%2Fb%3Fc');
  });
});

describe('clock', () => {
  it('formats minutes and hours', () => {
    expect(clock(65_000)).toBe('1:05');
    expect(clock(3_725_000)).toBe('1:02:05');
    expect(clock(-5)).toBe('0:00');
  });
});
