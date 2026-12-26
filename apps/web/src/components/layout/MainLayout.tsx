import { lazy, Suspense, useState } from 'react';
import { Outlet, useLocation } from 'react-router';
import { useTranslation } from 'react-i18next';
import { Sidebar } from './Sidebar';
import { Header } from './Header';
import { GlobalStatusStrip } from './GlobalStatusStrip';
import { WhatsNewOverlay } from '@/features/whats-new/WhatsNewOverlay';
import { FirstSaleGuide } from '@/features/onboarding/FirstSaleGuide';
import { AutoUpdateBanner } from '@/features/company/AutoUpdateBanner';
import { useAuth } from '@/features/auth/AuthProvider';
import { cn } from '@/lib/utils';
import { TillStripSlot, useTillShell } from './tillShell';

const RecoveryCodesBanner = lazy(() =>
  import('@/features/auth/RecoveryCodesBanner').then(module => ({
    default: module.RecoveryCodesBanner,
  }))
);

export function MainLayout() {
  const { t } = useTranslation('common');
  const { user } = useAuth();
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [mobileSidebarOpen, setMobileSidebarOpen] = useState(false);
  const [firstSaleGuideRequest, setFirstSaleGuideRequest] = useState(0);
  const location = useLocation();
  const tillShell = useTillShell();
  const [stripSlot, setStripSlot] = useState<HTMLDivElement | null>(null);

  return (
    <div className="app-shell">
      <a
        href="#main-content"
        className="sr-only focus:not-sr-only focus:fixed focus:left-4 focus:top-4 focus:z-[60] focus:rounded-lg focus:border focus:border-line-strong focus:bg-surface focus:px-4 focus:py-2 focus:text-sm focus:font-semibold focus:text-foreground focus:shadow-panel"
      >
        {t('actions.skipToContent')}
      </a>
      <Sidebar
        collapsed={sidebarCollapsed}
        drawerOnly={tillShell}
        mobileOpen={mobileSidebarOpen}
        onToggleCollapse={() => setSidebarCollapsed(current => !current)}
        onCloseMobile={() => setMobileSidebarOpen(false)}
      />

      <div
        className={cn(
          'operator-workspace relative min-h-screen min-w-0 transition-[margin] duration-300',
          !tillShell && (sidebarCollapsed ? 'xl:ml-[6.5rem]' : 'xl:ml-[18.5rem]')
        )}
      >
        <Header
          stripSlotRef={tillShell ? setStripSlot : undefined}
          onOpenSidebar={() => setMobileSidebarOpen(true)}
          onOpenFirstSaleGuide={() => setFirstSaleGuideRequest(request => request + 1)}
        />
        <GlobalStatusStrip />
        {user?.role === 'admin' && (
          <Suspense fallback={null}>
            <RecoveryCodesBanner />
          </Suspense>
        )}
        <AutoUpdateBanner />
        <FirstSaleGuide
          openRequest={firstSaleGuideRequest}
          autoOpen={location.pathname === '/dashboard'}
        />

        <main
          id="main-content"
          tabIndex={-1}
          className={cn(
            'operator-canvas min-w-0 outline-none',
            tillShell ? 'px-3 py-2' : 'px-4 py-4 sm:px-6 sm:py-6 xl:px-8'
          )}
        >
          <TillStripSlot value={stripSlot}>
            <Outlet />
          </TillStripSlot>
        </main>
      </div>
      {/* per-release announcement overlay. Surfaces once
        the user has logged in and the whatsNew.listUnseen query
        returns rows; persists dismissals via markSeen so the same
        entry does not reappear. */}
      <WhatsNewOverlay />
    </div>
  );
}
