// The device's state, kept current by the API's event stream. Every resource
// arrives once when the stream opens and again whenever it changes, so the
// screens only read from here and never poll.

import { api, ApiError } from './api';
import { RESOURCE_NAMES, type Resources } from './types';

export type Connection = 'checking' | 'unauthenticated' | 'connected' | 'offline';

class Live {
  connection = $state<Connection>('checking');
  resources = $state<Partial<Resources>>({});
  private source: EventSource | null = null;
  private retry: ReturnType<typeof setTimeout> | null = null;

  /** Find out whether this browser is enrolled, then follow the device. */
  async start(): Promise<void> {
    this.stop();
    this.connection = 'checking';
    try {
      await api.request('GET', '/bluetooth');
    } catch (error) {
      if (error instanceof ApiError && error.unauthenticated) {
        this.connection = 'unauthenticated';
        return;
      }
      this.connection = 'offline';
      this.schedule();
      return;
    }
    this.follow();
  }

  private follow(): void {
    const source = new EventSource('/api/v1/events');
    this.source = source;
    for (const name of RESOURCE_NAMES) {
      source.addEventListener(name, (event) => {
        this.resources[name] = JSON.parse((event as MessageEvent<string>).data);
        this.connection = 'connected';
      });
    }
    source.onerror = () => {
      // The browser reconnects by itself while the server answers; a
      // closed stream means the credential is gone or the server is.
      if (source.readyState === EventSource.CLOSED) {
        this.connection = 'offline';
        void this.start();
      } else {
        this.connection = 'offline';
      }
    };
  }

  private schedule(): void {
    this.retry = setTimeout(() => void this.start(), 5000);
  }

  stop(): void {
    this.source?.close();
    this.source = null;
    if (this.retry) clearTimeout(this.retry);
    this.retry = null;
  }
}

export const live = new Live();
