/** Binds the scale IPC core to ipcMain; one serial read at a time on this device. */
import { app } from 'electron';
import { join } from 'node:path';
import * as desktopSession from '../session/desktopSession.js';
import { createScalePreferences } from '../scale/preferences.js';
import { readScaleWeight } from '../scale/reader.js';
import { createModuleLogger } from '@puntovivo/server/desktop-main';
import {
  listSerialPorts,
  loadSerialBinding,
  onSerialBindingLoadError,
  openSerialScalePort,
} from '../scale/serial-port.js';
import { captureDesktopIpcSessionResult } from './session-authorization.js';
import {
  createBoundedScaleReadQueue,
  getScaleSettings,
  getScaleStatus,
  readScale,
  saveScaleSettings,
  testScale,
  type ScaleDependencies,
} from './scale-handlers.js';
import type { TrustedIpcRegistrar } from './trusted-ipc.ts';

const scaleLog = createModuleLogger('scale');

export function registerScaleIpc(deps: { ipc: TrustedIpcRegistrar }): void {
  const { handleTrusted } = deps.ipc;
  onSerialBindingLoadError(error =>
    scaleLog.warn({ err: error }, 'serial scale driver unavailable')
  );
  const preferences = createScalePreferences(join(app.getPath('userData'), 'scale-preferences'));
  // Two reads on one serial port would interleave their frames.
  const readWeight = createBoundedScaleReadQueue(config =>
    readScaleWeight(config, openSerialScalePort)
  );
  const scaleDeps: ScaleDependencies = {
    session: desktopSession,
    captureSession: desktopSession.captureSessionGuard,
    driverAvailable: async () => (await loadSerialBinding()) !== null,
    listPorts: listSerialPorts,
    read: preferences.read,
    write: preferences.write,
    readWeight,
  };

  handleTrusted('scale:get-status', () =>
    captureDesktopIpcSessionResult(() => getScaleStatus(scaleDeps))
  );
  handleTrusted('scale:get-settings', () =>
    captureDesktopIpcSessionResult(() => getScaleSettings(scaleDeps))
  );
  handleTrusted('scale:save-settings', (_event, config: unknown) =>
    captureDesktopIpcSessionResult(() => saveScaleSettings(config, scaleDeps))
  );
  handleTrusted('scale:test', (_event, config: unknown) =>
    captureDesktopIpcSessionResult(() => testScale(config, scaleDeps))
  );
  handleTrusted('scale:read', () => captureDesktopIpcSessionResult(() => readScale(scaleDeps)));
}
