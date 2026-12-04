/**
 * Lets at most `max` tasks run at once and up to `maxQueued` wait in arrival
 * order; `run` refuses anything beyond that with CONCURRENCY_LIMIT_FULL.
 */
export function createConcurrencyLimit(max: number, maxQueued = Number.POSITIVE_INFINITY) {
  let active = 0;
  const waiting: Array<() => void> = [];
  const hasRoom = () => active < max || waiting.length < maxQueued;

  async function run<T>(task: () => Promise<T>): Promise<T> {
    if (!hasRoom()) throw new Error('CONCURRENCY_LIMIT_FULL');
    if (active >= max) {
      // The finishing task hands its slot over directly, so nobody can jump the queue.
      await new Promise<void>(resolve => waiting.push(resolve));
    } else {
      active += 1;
    }
    try {
      return await task();
    } finally {
      const next = waiting.shift();
      if (next) next();
      else active -= 1;
    }
  }

  return { run, hasRoom };
}
