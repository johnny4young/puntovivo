export type AutoUpdateState =
  | 'unavailable'
  | 'idle'
  | 'checking'
  | 'available'
  | 'downloaded'
  | 'error';

/**
 * How an available update is delivered to the user:
 *   - `auto`: Squirrel downloads + installs in the background (public repo).
 *   - `manual`: the updater only detects + notifies; the user downloads the
 *     release themselves (private repo, notify-only mode).
 */
export type AutoUpdateInstallMode = 'auto' | 'manual';
export type AutoUpdateRolloutMode = 'normal' | 'rollback';

export interface AutoUpdateStatus {
  isAvailable: boolean;
  state: AutoUpdateState;
  /** Whether updates install automatically (`auto`) or are user-driven (`manual`). */
  installMode: AutoUpdateInstallMode;
  currentVersion: string;
  lastCheckedAt: string | null;
  /** Last observed transition to a different installed app version. */
  lastUpdatedAt: string | null;
  /** Version of the last fully downloaded artifact retained across restarts. */
  downloadedVersion: string | null;
  downloadedAt: string | null;
  /** True only after this process reconfirms the persisted artifact identity. */
  installReady: boolean;
  /** Highest installed version sealed outside the mutable update feed. */
  updateFloorVersion: string | null;
  rolloutMode: AutoUpdateRolloutMode | null;
  rolloutPercentage: 10 | 50 | 100 | null;
  rolloutTargetVersion: string | null;
  rolloutPolicyCheckedAt: string | null;
  releaseName: string | null;
  releaseNotes: string | null;
  releaseDate: string | null;
  /** In `manual` mode this is the release PAGE the user opens to download. */
  updateUrl: string | null;
  error: string | null;
  reason: string | null;
}

export interface AutoUpdateActionResult {
  success: boolean;
  error?: string;
}
