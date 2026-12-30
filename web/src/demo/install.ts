// Puts the simulated speaker where the app looks for a real one. Has to be
// evaluated before the app.

import { BASE } from '../lib/api';
import { RESOURCE_NAMES, type Resources } from '../lib/types';
import { Refusal, Speaker } from './speaker';

const PING_MS = 15_000;

/** `fetch` for the API. Nothing leaves the browser. */
export function fetcher(speaker: Speaker): typeof fetch {
  return async (input, init) => {
    const path = String(input).slice(BASE.length);
    try {
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      const answer = speaker.answer(init?.method ?? 'GET', path, body);
      return answer === undefined ? new Response(null, { status: 204 }) : Response.json(answer);
    } catch (error) {
      if (!(error instanceof Refusal)) throw error;
      return Response.json({ type: error.type, detail: error.message }, { status: error.status });
    }
  };
}

/** An `EventSource` for the API's stream of events. */
export function eventSource(speaker: Speaker) {
  return class extends EventTarget {
    static readonly CLOSED = 2;
    readyState = 1;
    onerror: (() => void) | null = null;
    private readonly unfollow: () => void;
    private readonly ping: ReturnType<typeof setInterval>;

    constructor() {
      super();
      this.unfollow = speaker.follow((name) => this.send(name));
      this.ping = setInterval(() => this.dispatchEvent(new MessageEvent('ping')), PING_MS);
      // Everything once, when the app is listening.
      setTimeout(() => RESOURCE_NAMES.forEach((name) => this.send(name)));
    }

    private send(name: keyof Resources) {
      if (this.readyState === 2) return;
      this.dispatchEvent(new MessageEvent(name, { data: JSON.stringify(speaker.read(name)) }));
    }

    close() {
      this.readyState = 2;
      this.unfollow();
      clearInterval(this.ping);
    }
  };
}

if (typeof window !== 'undefined') {
  const speaker = new Speaker();
  window.fetch = fetcher(speaker);
  window.EventSource = eventSource(speaker) as unknown as typeof EventSource;
}
