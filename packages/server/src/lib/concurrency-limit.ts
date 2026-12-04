/** Returns a runner that lets at most `max` tasks run at once; the rest wait in arrival order. */
export function createConcurrencyLimit(max: number) {
  let active = 0;
  const waiting: Array<() => void> = [];

  return async function run<T>(task: () => Promise<T>): Promise<T> {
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
  };
}
