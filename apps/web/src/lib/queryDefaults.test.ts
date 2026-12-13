import { MutationObserver, onlineManager, QueryClient, QueryObserver } from '@tanstack/react-query';
import { afterEach, expect, it, vi } from 'vitest';
import { QUERY_DEFAULT_OPTIONS } from './queryDefaults';

afterEach(() => onlineManager.setOnline(true));

it('runs queries and mutations while the browser reports no network', async () => {
  const client = new QueryClient({ defaultOptions: QUERY_DEFAULT_OPTIONS });
  const charge = vi.fn(async () => 'charged');
  const quote = vi.fn(async () => 'quoted');
  onlineManager.setOnline(false);

  void client.fetchQuery({ queryKey: ['quote'], queryFn: quote });
  void new MutationObserver(client, { mutationFn: charge }).mutate();

  await vi.waitFor(() => {
    expect(quote).toHaveBeenCalledOnce();
    expect(charge).toHaveBeenCalledOnce();
  });
  client.clear();
});

it('refetches stale queries when the network comes back', async () => {
  const client = new QueryClient({ defaultOptions: QUERY_DEFAULT_OPTIONS });
  client.mount();
  const quote = vi.fn(async () => 'quoted');
  const unsubscribe = new QueryObserver(client, {
    queryKey: ['quote'],
    queryFn: quote,
    staleTime: 0,
  }).subscribe(() => {});
  await vi.waitFor(() => expect(client.isFetching()).toBe(0));
  expect(quote).toHaveBeenCalledOnce();

  onlineManager.setOnline(false);
  onlineManager.setOnline(true);

  await vi.waitFor(() => expect(quote).toHaveBeenCalledTimes(2));
  unsubscribe();
  client.unmount();
  client.clear();
});
