import { Radio, WifiOff } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { cn } from '@/lib/utils';
import type { LiveState } from './useCompanionLive';

export function CompanionConnection({ liveState }: { liveState: LiveState }) {
  const { t } = useTranslation('companion');
  return (
    <p
      className={`flex min-w-0 items-center gap-1.5 text-sm ${
        liveState === 'open' ? 'text-success-700' : 'text-fg3'
      }`}
      data-testid="companion-connection"
      role="status"
    >
      {liveState === 'open' ? (
        <Radio className="h-4 w-4 shrink-0" aria-hidden="true" />
      ) : (
        <WifiOff className="h-4 w-4 shrink-0" aria-hidden="true" />
      )}
      <span className="min-w-0 break-words">{t(`connection.${liveState}`)}</span>
    </p>
  );
}

/** The live state as the pill beside an owner screen's title. */
export function CompanionLivePill({ liveState }: { liveState: LiveState }) {
  return (
    <div
      className={cn(
        'max-w-full rounded-2xl px-3 py-1',
        liveState === 'open' ? 'bg-success-50' : 'bg-surface-2'
      )}
    >
      <CompanionConnection liveState={liveState} />
    </div>
  );
}
