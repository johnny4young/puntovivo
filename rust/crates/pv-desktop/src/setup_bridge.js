// The session.completeSetup the Electron preload offers. The shell adds the installation code.
(() => {
  // WebView2 also runs this in subframes.
  if (window !== window.top) return;
  const key = '__KEY__';
  const waiting = new Map();
  let lastId = 0;
  Object.defineProperty(window, '__puntovivoSetupReply', {
    value: (id, result) => {
      waiting.get(id)?.(result);
      waiting.delete(id);
    },
  });
  const completeSetup = input =>
    new Promise(resolve => {
      lastId += 1;
      window.ipc.postMessage(JSON.stringify({ key, id: lastId, input }));
      waiting.set(lastId, resolve);
    });
  window.api = { session: { completeSetup } };
})();
