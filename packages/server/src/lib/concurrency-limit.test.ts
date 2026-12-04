import { describe, expect, it } from 'vitest';
import { createConcurrencyLimit } from './concurrency-limit.js';

function deferred() {
  let resolve!: () => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const settle = () => new Promise(resolve => setImmediate(resolve));

describe('concurrency limit', () => {
  it('starts queued tasks one at a time in arrival order', async () => {
    const limit = createConcurrencyLimit(1);
    const gates = [deferred(), deferred(), deferred()];
    const started: number[] = [];
    const runs = gates.map((gate, index) =>
      limit.run(async () => {
        started.push(index);
        await gate.promise;
        return index;
      })
    );

    await settle();
    expect(started).toEqual([0]);
    gates[0]!.resolve();
    await settle();
    expect(started).toEqual([0, 1]);
    gates[1]!.resolve();
    gates[2]!.resolve();
    await expect(Promise.all(runs)).resolves.toEqual([0, 1, 2]);
    expect(started).toEqual([0, 1, 2]);
  });

  it('releases the slot when a task throws', async () => {
    const limit = createConcurrencyLimit(1);
    const failing = deferred();
    const first = limit.run(() => failing.promise);
    let secondStarted = false;
    const second = limit.run(async () => {
      secondStarted = true;
    });

    await settle();
    expect(secondStarted).toBe(false);
    failing.reject(new Error('boom'));
    await expect(first).rejects.toThrow('boom');
    await second;
    expect(secondStarted).toBe(true);
  });

  it('runs up to the configured number of tasks together', async () => {
    const limit = createConcurrencyLimit(2);
    const gates = [deferred(), deferred(), deferred()];
    const started: number[] = [];
    const runs = gates.map((gate, index) =>
      limit.run(async () => {
        started.push(index);
        await gate.promise;
      })
    );

    await settle();
    expect(started).toEqual([0, 1]);
    gates[1]!.resolve();
    await settle();
    expect(started).toEqual([0, 1, 2]);
    gates[0]!.resolve();
    gates[2]!.resolve();
    await Promise.all(runs);
  });

  it('refuses work once the queue is full and makes room when a task ends', async () => {
    const limit = createConcurrencyLimit(1, 1);
    const running = deferred();
    const queued = deferred();
    const first = limit.run(() => running.promise);
    const second = limit.run(() => queued.promise);

    expect(limit.hasRoom()).toBe(false);
    let refusedStarted = false;
    await expect(
      limit.run(async () => {
        refusedStarted = true;
      })
    ).rejects.toThrow('CONCURRENCY_LIMIT_FULL');
    expect(refusedStarted).toBe(false);

    running.resolve();
    await first;
    await settle();
    expect(limit.hasRoom()).toBe(true);
    queued.resolve();
    await second;
  });
});
