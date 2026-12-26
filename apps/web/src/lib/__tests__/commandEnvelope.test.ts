import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  COMMAND_ENVELOPE_HEADER,
  DEVICE_ID_HEADER,
  buildCriticalCommandHeaders,
  envelopeToHeaderValue,
  generateUuid,
  mintEnvelope,
} from '../commandEnvelope';

const UUID_V4_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;

describe('commandEnvelope', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('acuña un sobre delegando en crypto.randomUUID para identificadores distintos y marca de tiempo ISO', () => {
    const randomUuidSpy = vi
      .spyOn(crypto, 'randomUUID')
      .mockReturnValueOnce('11111111-1111-4111-8111-111111111111')
      .mockReturnValueOnce('22222222-2222-4222-8222-222222222222');

    const envelope = mintEnvelope();

    expect(randomUuidSpy).toHaveBeenCalledTimes(2);
    expect(envelope.operationId).toBe('11111111-1111-4111-8111-111111111111');
    expect(envelope.idempotencyKey).toBe('22222222-2222-4222-8222-222222222222');
    expect(Number.isFinite(Date.parse(envelope.clientCreatedAt))).toBe(true);
  });

  it('genera un UUID v4 válido con el respaldo cuando crypto.randomUUID no está disponible', () => {
    vi.stubGlobal('crypto', {});

    const fallbackId = generateUuid();

    expect(fallbackId).toMatch(UUID_V4_PATTERN);
  });

  it('serializa el sobre y construye las cabeceras de comando crítico con el identificador del dispositivo', () => {
    const envelope = {
      operationId: '11111111-1111-4111-8111-111111111111',
      idempotencyKey: '22222222-2222-4222-8222-222222222222',
      clientCreatedAt: '2026-08-15T12:00:00.000Z',
    };

    const headers = buildCriticalCommandHeaders('dev-caja-01', envelope);

    expect(headers[DEVICE_ID_HEADER]).toBe('dev-caja-01');
    expect(headers[COMMAND_ENVELOPE_HEADER]).toBe(envelopeToHeaderValue(envelope));
    expect(JSON.parse(headers[COMMAND_ENVELOPE_HEADER]!)).toEqual(envelope);
  });
});
