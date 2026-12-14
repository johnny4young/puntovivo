import {
  CalendarClock,
  CircleHelp,
  KeyRound,
  LogOut,
  Menu,
  Search,
  ShieldCheck,
  User,
  UserRoundCog,
} from 'lucide-react';
import { lazy, Suspense, useEffect, useRef, useState, type Ref } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router';
import { Select } from '@/components/form-controls/Select';
import { Modal } from '@/components/form-controls/Modal';
import { RouteErrorBoundary } from '@/components/feedback/AppErrorBoundary';
import { StaffSwitchModal } from '@/features/auth/StaffSwitchModal';
import { useRecoveryCodeMissing } from '@/features/auth/useRecoveryCodeMissing';
import { useAuth } from '@/features/auth/AuthProvider';
import { useTenant } from '@/features/tenant/TenantProvider';
import { FiscalContingencyIndicator } from '@/features/fiscal/FiscalContingencyIndicator';
import { SyncConflictsPill } from './SyncConflictsPill';
import { TimeClockControl } from '@/features/staff/TimeClockControl';
import { useCommandPalette } from '@/components/feedback/CommandPaletteProvider';
import { Button } from '@/components/ui';
import { LanguageSelector } from '@/components/form-controls/LanguageSelector';
import { cn, isOnline } from '@/lib/utils';
import { ariaKeyshortcutsFor, formatKeysForDisplay, getShortcutById } from '@/lib/shortcuts';
import { useHeaderTitle } from './useHeaderTitle';

const ChangePasswordModal = lazy(() =>
  import('@/features/auth/ChangePasswordModal').then(module => ({
    default: module.ChangePasswordModal,
  }))
);

const RecoveryCodeModal = lazy(() =>
  import('@/features/auth/RecoveryCodeModal').then(module => ({
    default: module.RecoveryCodeModal,
  }))
);
const LossPreventionAlertCenter = lazy(() =>
  import('@/features/loss-prevention/LossPreventionAlertCenter').then(module => ({
    default: module.LossPreventionAlertCenter,
  }))
);
// The approval workflow exists only inside the opened account menu, not at boot.
const ManagerApprovalQueue = lazy(() =>
  import('@/features/approvals/ManagerApprovalQueue').then(module => ({
    default: module.ManagerApprovalQueue,
  }))
);

interface HeaderProps {
  onOpenSidebar: () => void;
  onOpenFirstSaleGuide?: () => void;
  /** Till shell: one row, with this slot for the register strip in place of the page title. */
  stripSlotRef?: Ref<HTMLDivElement> | undefined;
}

export function Header({ onOpenSidebar, onOpenFirstSaleGuide, stripSlotRef }: HeaderProps) {
  const isTill = !!stripSlotRef;
  const { user, logout } = useAuth();
  const { currentSite, currentTenant, isLoadingSites, sites, switchSite } = useTenant();
  const { t } = useTranslation(['common', 'nav', 'auth', 'setup']);
  const { kickerKey, titleKey } = useHeaderTitle();
  const { openPalette } = useCommandPalette();
  const navigate = useNavigate();
  const [online, setOnline] = useState(isOnline());
  const [showUserMenu, setShowUserMenu] = useState(false);
  const [isChangePasswordOpen, setIsChangePasswordOpen] = useState(false);
  const [isStaffSwitchOpen, setIsStaffSwitchOpen] = useState(false);
  const [isRecoveryCodeOpen, setIsRecoveryCodeOpen] = useState(false);
  const recoveryCodeMissing = useRecoveryCodeMissing(user?.role === 'admin');
  const userMenuId = 'header-user-menu';
  const accountRef = useRef<HTMLDivElement>(null);
  const accountButtonRef = useRef<HTMLButtonElement>(null);
  const paletteShortcut = getShortcutById('palette.open');
  const paletteShortcutLabel = paletteShortcut ? formatKeysForDisplay(paletteShortcut.keys) : null;
  const quickSearchLabel = [t('common:quickSearch'), paletteShortcutLabel]
    .filter(Boolean)
    .join(' ');
  const roleLabel = user ? t(`common:userMenu.roles.${user.role}`) : t('common:session');

  useEffect(() => {
    const handleOnline = () => setOnline(true);
    const handleOffline = () => setOnline(false);

    window.addEventListener('online', handleOnline);
    window.addEventListener('offline', handleOffline);

    return () => {
      window.removeEventListener('online', handleOnline);
      window.removeEventListener('offline', handleOffline);
    };
  }, []);

  useEffect(() => {
    if (!showUserMenu) return;
    const closeOnOutsidePointer = (event: PointerEvent) => {
      if (event.target instanceof Node && !accountRef.current?.contains(event.target)) {
        setShowUserMenu(false);
      }
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      // Let a nested select or modal consume Escape before closing its parent.
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      setShowUserMenu(false);
      accountButtonRef.current?.focus();
    };
    document.addEventListener('pointerdown', closeOnOutsidePointer);
    document.addEventListener('keydown', closeOnEscape);
    return () => {
      document.removeEventListener('pointerdown', closeOnOutsidePointer);
      document.removeEventListener('keydown', closeOnEscape);
    };
  }, [showUserMenu]);

  const siteOptions = sites.map(site => ({
    value: site.id,
    label: site.name,
  }));

  return (
    <header
      className={cn(
        'sticky top-0 z-30',
        isTill ? 'shrink-0 px-3 pt-2' : 'px-4 pt-4 sm:px-6 xl:px-[22px]'
      )}
    >
      <div
        className={cn(
          'operator-header-deck grid grid-cols-[auto_minmax(0,1fr)_auto_auto] items-center gap-2 rounded-[16px] border border-line/80 backdrop-blur-xl md:flex',
          isTill ? 'px-2 py-1' : 'px-3.5 py-2.5 xl:gap-3'
        )}
      >
        <Button
          variant="outline"
          size="icon"
          className={cn('mobile-shell-toggle shrink-0 rounded-full', !isTill && 'xl:hidden')}
          onClick={onOpenSidebar}
          aria-label={t('auth:login.openNavigation')}
        >
          <Menu className="h-5.5 w-5.5 shrink-0 text-current" strokeWidth={2.35} />
        </Button>

        {stripSlotRef ? (
          <div ref={stripSlotRef} className="min-w-0 flex-1" data-testid="header-till-strip" />
        ) : (
          <div
            data-testid="header-page-heading"
            className="flex min-w-0 flex-col gap-0.5 border-r border-line/70 pr-3 md:flex-1 xl:w-64 xl:flex-none 2xl:w-72"
          >
            {/*  slice B: bumped the header page-kicker from
                text-primary-600 (oklch L=0.61, axe 3.65:1) to
                text-primary-800 (oklch L=0.45) so the brand-blue
                uppercase kicker clears WCAG AA 4.5:1 against
                --background. */}
            <p className="truncate text-[9.5px] font-semibold uppercase tracking-[0.24em] text-primary-800">
              {t(kickerKey)}
            </p>
            <h2 className="truncate font-display text-[16px] leading-none tracking-[-0.02em] text-secondary-950 sm:text-[18px] lg:text-[22px] lg:tracking-[-0.03em]">
              {t(titleKey)}
            </h2>
            <p
              // slice B: bumped tenant-badge from
              // text-secondary-500 to text-fg2 so the 9.5px uppercase
              // tag clears WCAG AA 4.5:1 against --background.
              className="hidden truncate text-[9.5px] font-semibold uppercase tracking-[0.2em] text-fg2 lg:block"
              data-testid="header-tenant-badge"
              title={currentTenant?.name}
            >
              {currentTenant?.name ?? ''}
            </p>
          </div>
        )}

        <div className={cn('relative w-10 min-w-10', !isTill && 'xl:w-auto xl:flex-1')}>
          <Search
            className={cn(
              'pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-secondary-500',
              !isTill && 'xl:left-4'
            )}
          />
          <button
            type="button"
            onClick={openPalette}
            aria-label={t('common:quickSearchAria', { label: quickSearchLabel })}
            aria-keyshortcuts={ariaKeyshortcutsFor('palette.open')}
            className={cn(
              'pv-command-trigger flex h-10 w-full items-center border border-line-strong/55 bg-surface-2/70 px-0 text-left text-[13px] text-secondary-500 outline-none transition hover:border-primary-200 hover:bg-surface-2 focus:border-primary-300 focus:bg-surface-2 focus:ring-4 focus:ring-primary-100/60',
              !isTill && 'xl:px-3.5 xl:pl-10'
            )}
          >
            <span className={cn('hidden min-w-0 flex-1 truncate', !isTill && 'xl:block')}>
              {t('common:quickSearch')}
            </span>
            {paletteShortcutLabel && (
              <span
                className={cn(
                  'ml-3 hidden shrink-0 rounded-md border border-line/70 bg-surface px-1.5 py-0.5 text-[10px] font-semibold text-secondary-600',
                  !isTill && '2xl:inline'
                )}
              >
                {paletteShortcutLabel}
              </span>
            )}
          </button>
        </div>

        <div
          className={cn(
            'col-span-4 row-start-2 flex min-w-0 items-center gap-2 md:flex-none',
            isTill ? 'md:w-32 xl:w-40' : 'md:w-44 xl:w-48'
          )}
        >
          <div className="min-w-0 flex-1">
            <Select
              // Names the trigger button so automation can pin the active site
              // without guessing at position: the control's own label is the
              // current site name, which is the value under test.
              name="site"
              options={siteOptions}
              value={currentSite?.id ?? null}
              onChange={value => {
                if (typeof value === 'string') {
                  void switchSite(value);
                }
              }}
              placeholder={isLoadingSites ? t('common:loadingSites') : t('common:selectSite')}
              disabled={isLoadingSites || siteOptions.length <= 1}
              className="pv-control-select h-10 border-line/70 bg-surface-2/70 px-3 text-[12.5px]"
            />
          </div>
        </div>

        <div className="col-span-4 row-start-3 min-w-0 empty:hidden xl:flex-none">
          <FiscalContingencyIndicator />
        </div>

        <div className="col-start-4 row-start-1 flex shrink-0 items-center gap-2">
          <SyncConflictsPill />
          <div
            className={cn(
              'pv-signal-chip hidden items-center gap-1.5 px-3 py-2',
              // The register strip carries its own connection pill.
              !isTill && '2xl:inline-flex',
              online ? 'bg-success-50 text-success-700' : 'bg-warning-50 text-warning-700'
            )}
          >
            <span
              className={
                online
                  ? 'h-1.5 w-1.5 rounded-full bg-success-500'
                  : 'h-1.5 w-1.5 rounded-full bg-warning-500'
              }
            />
            <span className="text-[11px] font-semibold uppercase tracking-[0.12em]">
              {online ? t('common:status.online') : t('common:status.offline')}
            </span>
          </div>

          {/* Loss-prevention rules run without the anomaly-detection module, so their alerts do too. */}
          {user &&
            ['admin', 'manager'].includes(user.role) &&
            (currentSite ? (
              <Suspense
                fallback={
                  <span className="hidden h-10 w-10 shrink-0 sm:block" aria-hidden="true" />
                }
              >
                <LossPreventionAlertCenter siteId={currentSite.id} />
              </Suspense>
            ) : (
              <span className="hidden h-10 w-10 shrink-0 sm:block" aria-hidden="true" />
            ))}

          <div ref={accountRef} className="relative shrink-0">
            <button
              ref={accountButtonRef}
              type="button"
              className="pv-control-key pv-control-user inline-flex h-10 items-center gap-2 border border-line/70 bg-surface-2/70 py-1.5 pl-2 pr-3 text-secondary-700 transition hover:border-primary-200 hover:bg-primary-50/80 hover:text-primary-700"
              onClick={() => setShowUserMenu(current => !current)}
              aria-label={t('common:userMenu.aria', {
                name: user?.name ?? t('common:user'),
                role: roleLabel,
              })}
              aria-expanded={showUserMenu}
              aria-controls={showUserMenu ? userMenuId : undefined}
            >
              <span className="pointer-events-none relative flex h-[30px] w-[30px] items-center justify-center rounded-full bg-primary-100 text-primary-700">
                <User className="h-3.5 w-3.5" />
                {recoveryCodeMissing && (
                  <span
                    aria-hidden="true"
                    data-testid="recovery-code-missing-dot"
                    className="absolute -right-0.5 -top-0.5 h-2.5 w-2.5 rounded-full bg-warning-500"
                  />
                )}
              </span>
              <span className="pointer-events-none hidden min-w-0 text-left xl:block">
                <span className="block max-w-[8.5rem] truncate text-[12.5px] font-semibold text-secondary-950">
                  {user?.name ?? t('common:user')}
                </span>{' '}
                <span className="block truncate text-[10.5px] leading-none text-fg2">
                  {roleLabel}
                </span>
              </span>
            </button>

            {showUserMenu && (
              <div
                id={userMenuId}
                className="operator-popover absolute right-0 z-20 mt-3 max-h-[calc(100vh-7rem)] w-[min(18rem,calc(100vw-4rem))] animate-pop-in overflow-y-auto rounded-[14px] border border-line p-3"
              >
                <div className="card-inset px-4 py-3">
                  <p className="break-words text-sm font-semibold text-secondary-950">
                    {user?.name}
                  </p>
                  <p className="mt-1 break-all text-xs text-fg2">{user?.email}</p>
                </div>
                <div className="mt-3 px-1">
                  <LanguageSelector compact />
                </div>
                <Button
                  variant="ghost"
                  size="compact"
                  onClick={() => {
                    setShowUserMenu(false);
                    void navigate('/my-schedule');
                  }}
                  className="mt-3 w-full justify-start px-3"
                >
                  <CalendarClock className="h-4 w-4" />
                  {t('common:userMenu.mySchedule')}
                </Button>
                <Button
                  variant="ghost"
                  size="compact"
                  onClick={() => {
                    setShowUserMenu(false);
                    setIsChangePasswordOpen(true);
                  }}
                  className="mt-2 w-full justify-start px-3"
                >
                  <KeyRound className="h-4 w-4" />
                  {t('common:changePassword')}
                </Button>
                {user?.role === 'admin' && (
                  <Button
                    variant="ghost"
                    size="compact"
                    onClick={() => {
                      setShowUserMenu(false);
                      setIsRecoveryCodeOpen(true);
                    }}
                    className="mt-2 w-full justify-start px-3"
                  >
                    <ShieldCheck className="h-4 w-4" />
                    {t('auth:recoveryCode.title')}
                    {recoveryCodeMissing && (
                      <>
                        <span
                          aria-hidden="true"
                          className="ml-auto h-2 w-2 rounded-full bg-warning-500"
                        />{' '}
                        <span className="sr-only">{t('auth:recoveryCode.missing')}</span>
                      </>
                    )}
                  </Button>
                )}
                {user && ['admin', 'manager', 'cashier'].includes(user.role) && (
                  <>
                    <Button
                      variant="ghost"
                      size="compact"
                      onClick={() => {
                        setShowUserMenu(false);
                        setIsStaffSwitchOpen(true);
                      }}
                      className="mt-2 w-full justify-start px-3"
                    >
                      <UserRoundCog className="h-4 w-4" />
                      {t('common:switchCashier')}
                    </Button>
                    <TimeClockControl
                      site={currentSite ? { id: currentSite.id, name: currentSite.name } : null}
                    />
                  </>
                )}
                {onOpenFirstSaleGuide &&
                  (user?.role === 'admin' ||
                    user?.role === 'manager' ||
                    user?.role === 'cashier') && (
                    <Button
                      variant="ghost"
                      size="compact"
                      onClick={() => {
                        setShowUserMenu(false);
                        onOpenFirstSaleGuide();
                      }}
                      className="mt-2 w-full justify-start px-3"
                    >
                      <CircleHelp className="h-4 w-4" />
                      {t('setup:firstSale.helpAction')}
                    </Button>
                  )}
                {currentSite && user && ['admin', 'manager'].includes(user.role) && (
                  <Suspense fallback={null}>
                    <LossPreventionAlertCenter siteId={currentSite.id} variant="inline" />
                  </Suspense>
                )}
                {user && ['admin', 'manager'].includes(user.role) && (
                  <Suspense fallback={<p role="status">{t('common:status.loading')}</p>}>
                    <ManagerApprovalQueue />
                  </Suspense>
                )}
                <Button
                  variant="ghost"
                  size="compact"
                  onClick={logout}
                  className="mt-2 w-full justify-start px-3"
                >
                  <LogOut className="h-4 w-4" />
                  {t('common:signOut')}
                </Button>
              </div>
            )}
          </div>
        </div>
      </div>
      {isChangePasswordOpen && (
        <RouteErrorBoundary>
          <Suspense
            fallback={
              <Modal
                isOpen
                title={t('common:changePassword')}
                onClose={() => setIsChangePasswordOpen(false)}
              >
                <p role="status">{t('common:loading.pageDescription')}</p>
              </Modal>
            }
          >
            <ChangePasswordModal isOpen onClose={() => setIsChangePasswordOpen(false)} />
          </Suspense>
        </RouteErrorBoundary>
      )}
      {isStaffSwitchOpen && <StaffSwitchModal isOpen onClose={() => setIsStaffSwitchOpen(false)} />}
      {isRecoveryCodeOpen && (
        <RouteErrorBoundary>
          <Suspense fallback={null}>
            <RecoveryCodeModal onClose={() => setIsRecoveryCodeOpen(false)} />
          </Suspense>
        </RouteErrorBoundary>
      )}
    </header>
  );
}
