import type { DefaultOptions } from '@tanstack/react-query';

/**
 * The desktop app's server runs inside the app, so requests must not pause
 * when the browser reports no network: a paused charge would wait for Wi-Fi
 * and then fire on its own. `always` also turns off the refetch on reconnect,
 * which a remote server still needs.
 */
export const QUERY_DEFAULT_OPTIONS: DefaultOptions = {
  queries: {
    staleTime: 1000 * 60 * 5,
    retry: 1,
    networkMode: 'always',
    refetchOnReconnect: true,
  },
  mutations: { networkMode: 'always' },
};
