import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { live } from './live.svelte';

class FakeSource extends EventTarget {
  static CLOSED = 2;
  static opened: FakeSource[] = [];
  readyState = 1;
  onerror: (() => void) | null = null;
  constructor() {
    super();
    FakeSource.opened.push(this);
  }
  close() {
    this.readyState = 2;
  }
  send(name: string, data: unknown) {
    this.dispatchEvent(new MessageEvent(name, { data: JSON.stringify(data) }));
  }
}

const open = () => FakeSource.opened.filter((source) => source.readyState !== 2);

describe('live', () => {
  beforeEach(async () => {
    vi.useFakeTimers();
    FakeSource.opened = [];
    vi.stubGlobal('EventSource', FakeSource);
    vi.stubGlobal('fetch', async () => new Response('{}', { status: 200 }));
    await live.start();
  });
  afterEach(() => {
    live.stop();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('opens a silent stream again and takes the state from the new one', () => {
    open()[0].send('volume', { level: 10, muted: false });
    vi.advanceTimersByTime(46_000);
    expect(FakeSource.opened).toHaveLength(2);
    expect(open()).toHaveLength(1);
    open()[0].send('volume', { level: 75, muted: false });
    expect(live.resources.volume?.level).toBe(75);
  });

  it('keeps a quiet stream that pings', () => {
    for (let i = 0; i < 10; i += 1) {
      vi.advanceTimersByTime(15_000);
      open()[0].send('ping', {});
    }
    expect(FakeSource.opened).toHaveLength(1);
    expect(live.connection).toBe('connected');
  });

  it('replaces the stream when the page wakes', () => {
    live.refresh();
    expect(FakeSource.opened).toHaveLength(2);
    expect(open()).toHaveLength(1);
  });
});
