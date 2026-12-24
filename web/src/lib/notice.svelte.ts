// One line of feedback at the bottom of the screen, for failed actions.

import { ApiError } from './api';

class Notice {
  text = $state<string | null>(null);
  private timer: ReturnType<typeof setTimeout> | null = null;

  show(text: string): void {
    this.text = text;
    if (this.timer) clearTimeout(this.timer);
    this.timer = setTimeout(() => (this.text = null), 4000);
  }

  /** Run an action and report its failure, if any. */
  async run(action: () => Promise<unknown>): Promise<void> {
    try {
      await action();
    } catch (error) {
      this.show(describe(error));
    }
  }
}

export function describe(error: unknown): string {
  if (!(error instanceof ApiError)) return String(error);
  switch (error.type) {
    case 'unavailable':
      return 'The speaker is not ready. Try again in a moment.';
    case 'busy':
      return 'Something else is waiting for confirmation on the speaker.';
    case 'not_found':
      return 'That is not there any more.';
    case 'network':
      return 'The speaker cannot be reached.';
    case 'rate_limited':
      return 'Too many requests. Wait a minute.';
    default:
      return error.message;
  }
}

export const notice = new Notice();
