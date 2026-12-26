import { createServer, type AddressInfo, type Server, type Socket } from 'node:net';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('../services/peripherals/escpos/tcp-target-policy.js', async () => {
  const actual = await vi.importActual<
    typeof import('../services/peripherals/escpos/tcp-target-policy.js')
  >('../services/peripherals/escpos/tcp-target-policy.js');
  return {
    ...actual,
    resolveEscPosTcpTarget: vi.fn(async (host: string, port: number) => ({
      host,
      port,
      family: 4 as const,
    })),
  };
});

import {
  EscPosTransportError,
  TcpEscPosTransport,
} from '../services/peripherals/escpos/transport.js';

function startLocalTcpServer(onConnection: (socket: Socket) => void): Promise<{
  server: Server;
  port: number;
  sockets: Set<Socket>;
}> {
  return new Promise((resolve, reject) => {
    const sockets = new Set<Socket>();
    const server = createServer(socket => {
      sockets.add(socket);
      socket.on('close', () => sockets.delete(socket));
      onConnection(socket);
    });
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address() as AddressInfo;
      resolve({ server, port: address.port, sockets });
    });
  });
}

describe('TcpEscPosTransport resiliencia de socket', () => {
  const resources: Array<{ server: Server; sockets: Set<Socket> }> = [];

  afterEach(async () => {
    await Promise.all(
      resources.splice(0).map(({ server, sockets }) => {
        for (const socket of sockets) socket.destroy();
        return new Promise<void>(resolve => {
          server.close(() => resolve());
        });
      })
    );
  });

  it('no emite error no capturado cuando la impresora reinicia la conexión después de conectar', async () => {
    let resolveAccepted!: (socket: Socket) => void;
    const acceptedPromise = new Promise<Socket>(resolve => {
      resolveAccepted = resolve;
    });
    const { server, port, sockets } = await startLocalTcpServer(socket => {
      socket.on('error', () => {});
      resolveAccepted(socket);
    });
    resources.push({ server, sockets });

    const transport = new TcpEscPosTransport('127.0.0.1', port, 500);
    await transport.write(new Uint8Array([0x1b, 0x40]));
    const accepted = await acceptedPromise;

    accepted.resetAndDestroy();
    await new Promise(resolve => setTimeout(resolve, 40));

    await transport.close();
  });

  it('rechaza con DEVICE_TIMEOUT si la escritura supera el límite configurado', async () => {
    const { server, port, sockets } = await startLocalTcpServer(socket => {
      socket.on('error', () => {});
      socket.pause();
    });
    resources.push({ server, sockets });

    const transport = new TcpEscPosTransport('127.0.0.1', port, 80);
    await transport.write(new Uint8Array([0x1b, 0x40]));

    const internalSocket = (transport as unknown as { socket: Socket }).socket;
    vi.spyOn(internalSocket, 'write').mockImplementation((() => false) as Socket['write']);

    await expect(transport.write(new Uint8Array([0x0a]))).rejects.toMatchObject({
      name: EscPosTransportError.name,
      normalized: { kind: 'DEVICE_TIMEOUT' },
    });
    await transport.close();
  });
});
