import { useEffect } from 'react';
import { isEditableShortcutTarget } from '@/features/sales/salesKeyboard';
import { PRODUCT_SEARCH_UNIT_SELECT_ID } from '@/components/dialogs/productSearchSelection';
import { altChordLetter, hasOpenModalDialog } from '@/lib/shortcuts';

const SALE_PAYMENT_FORM_ID = 'sale-payment-form';

// explicit `| undefined` on optional fields.
interface SalesKeyboardShortcutsOptions {
  selectedItemKey: string | null;
  canCharge: boolean;
  canOpenSearch?: boolean | undefined;
  isProductSearchOpen: boolean;
  isPaymentModalOpen: boolean;
  onOpenSearch: () => void;
  onOpenPayment: () => void;
  onRemoveSelectedItem: (itemKey: string) => void;
  focusProductInput: () => void;
  focusQuantityInput: (itemKey: string) => void;
  focusDiscountInput: (itemKey: string) => void;
  // optional Ctrl/Cmd shortcuts. Omitting any of these
  // keeps the corresponding key from firing so consumers that do not
  // (yet) implement the flow are never surprised.
  /**
   * `canSuspend` must be `true` for Ctrl/Cmd+P to call `onSuspend`.
   * Typical caller gates on "cart has items AND the cart is not a
   * resumed server draft" (resumed drafts are finalized, not
   * re-suspended).
   */
  canSuspend?: boolean | undefined;
  onSuspend?: (() => void) | undefined;
  onToggleSuspendedPanel?: (() => void) | undefined;
  /**
   * `canToggleSuspendedPanel` must be `true` for Ctrl/Cmd+R to call
   * `onToggleSuspendedPanel` and preventDefault (blocking browser
   * reload). Without this gate the shortcut would hijack Ctrl+R on
   * the sales page even when no drafts are in flight, surprising
   * cashiers who reflexively hit reload. Callers set it to
   * `suspendedDraftsCount > 0 || isSuspendedPanelOpen`.
   */
  canToggleSuspendedPanel?: boolean | undefined;
  /**
   * Ctrl/Cmd+Shift+P — triggers the reprint flow for the selected
   * history row. The callback is only invoked if wired; the hook
   * itself does not enforce the "row selected" guard because the
   * caller (history table / sales page) knows whether there is
   * something to reprint.
   */
  onReprintSelectedHistoryRow?: (() => void) | undefined;
  /**
   * Ctrl/Cmd+Z undo for the active cart workspace.
   *
   * The hook never reads the undo stack itself; the callback is
   * always invoked when the user presses the binding outside
   * editable fields and the search / payment modals are closed.
   * It is up to the caller (SalesPage) to look at the workspace
   * store, decide whether anything is undoable, and surface the
   * appropriate toast — success when something was popped, info
   * when the stack was empty. This keeps the hook stateless and
   * lets the caller emit one consistent set of toasts whether the
   * user pressed Mod+Z or clicked the visible "Deshacer" button.
   */
  onUndo?: (() => void) | undefined;
  /**
   * F2 rapid-cash. Unlike most shortcuts, F2 stays
   * active even when the payment modal is open: outside the modal
   * it opens it in fast-cash mode; inside the modal it re-applies
   * the exact-cash amount on top of whatever was tipped. The
   * caller (SalesPage) routes both cases and owns the toast.
   *
   * The hook still respects `isEditableShortcutTarget` outside the
   * payment modal so typing F2 inside a product/search field keeps
   * the browser default instead of stealing focus. Once the payment
   * modal owns focus, F2 intentionally works from the amount input:
   * that is the cashier's "reset to exact cash" recovery path after
   * typing the wrong amount.
   *
   * F2 also stays suppressed when the product search dialog is
   * open — that overlay owns its own keyboard contract and the
   * cashier would not be reaching for "Cobrar" from inside it.
   */
  onFastCash?: () => void;
  // register lifecycle. Alt+N starts a fresh ticket,
  // Alt+A opens the cash-session modal, Alt+M the movement modal and
  // Alt+Shift+C the blind close. Each is optional so surfaces that do
  // not own the flow (component tests, future kiosks) keep compiling;
  // undefined simply leaves the combo inert.
  onNewSale?: (() => void) | undefined;
  onOpenCashSession?: (() => void) | undefined;
  onOpenCashMovement?: (() => void) | undefined;
  onOpenCashClose?: (() => void) | undefined;
  /** F9 opens the incident sheet; the open sheet owns F9 itself. */
  onOpenIncident?: (() => void) | undefined;
}

function focusPaymentForm() {
  const paymentForm = document.getElementById(SALE_PAYMENT_FORM_ID);
  if (paymentForm instanceof HTMLFormElement) {
    paymentForm.requestSubmit();
  }
}

function focusProductUnitSelect(): boolean {
  const unitSelect = document.getElementById(PRODUCT_SEARCH_UNIT_SELECT_ID);
  if (!(unitSelect instanceof HTMLSelectElement)) return false;
  unitSelect.focus();
  return true;
}

export function useSalesKeyboardShortcuts({
  selectedItemKey,
  canCharge,
  canOpenSearch = true,
  isProductSearchOpen,
  isPaymentModalOpen,
  onOpenSearch,
  onOpenPayment,
  onRemoveSelectedItem,
  focusProductInput,
  focusQuantityInput,
  focusDiscountInput,
  canSuspend = false,
  onSuspend,
  onToggleSuspendedPanel,
  canToggleSuspendedPanel = false,
  onReprintSelectedHistoryRow,
  onUndo,
  onFastCash,
  onNewSale,
  onOpenCashSession,
  onOpenCashMovement,
  onOpenCashClose,
  onOpenIncident,
}: SalesKeyboardShortcutsOptions) {
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      const key = event.key.toLowerCase();

      // Whitelist the page-level product search input from
      // the editable-target guards below.  restores focus to
      // this input after every modal close, so the cashier's natural
      // resting focus is here. Without the whitelist, Mod+Z / F2 from
      // the search input get suppressed and the keyboard-first
      // promise breaks. We keep the broader editable guard for every
      // other input (qty cells, discount cells, payment amount, etc.)
      // because text-level browser behaviours still take priority
      // when the cashier is mid-edit on a numeric field.
      const target = event.target;
      const isSalesSearchInput =
        target instanceof HTMLElement && target.id === 'sales-product-search-input';

      // Ctrl/Cmd-based shortcuts. These compete with
      // browser defaults (print, reload, devtools) so we
      // `preventDefault()` aggressively when we accept the key. Modal
      // overlays suppress them to avoid cross-talk with the payment
      // form submit key (Enter) etc.
      // A sheet or dialog over the register (Novedad, Devolución, cash) owns these keys,
      // so they never charge, suspend, undo or delete in the cart behind it.
      const behindDialog = !isPaymentModalOpen && !isProductSearchOpen && hasOpenModalDialog();

      if (event.metaKey || event.ctrlKey) {
        if (isPaymentModalOpen || isProductSearchOpen) {
          return;
        }
        if (!isPaymentModalOpen && !isSalesSearchInput && isEditableShortcutTarget(event.target)) {
          return;
        }

        // Ctrl/Cmd+Shift+P — reprint selected history row. Must come
        // before the bare Ctrl+P check because event.shiftKey alone
        // does not prevent the `key === 'p'` branch below from
        // matching otherwise.
        if (event.shiftKey && key === 'p') {
          if (onReprintSelectedHistoryRow) {
            event.preventDefault();
            onReprintSelectedHistoryRow();
          }
          return;
        }

        if (event.shiftKey) {
          // Any other shift-combo under Ctrl falls through to browser
          // defaults so we do not intercept the operator's
          // text-selection shortcuts.
          return;
        }

        if (key === 'p') {
          if (onSuspend && canSuspend && !behindDialog) {
            event.preventDefault();
            onSuspend();
          }
          return;
        }

        if (key === 'r') {
          // Guard: only hijack browser reload when there is actually
          // something for the panel to show (drafts) or the panel is
          // already open and the operator wants to close it.
          if (onToggleSuspendedPanel && canToggleSuspendedPanel) {
            event.preventDefault();
            onToggleSuspendedPanel();
          }
          return;
        }

        if (key === 'z') {
          // Ctrl/Cmd+Z undo. The
          // `isEditableShortcutTarget` short-circuit above already
          // preserved the browser-native text undo inside inputs,
          // so reaching this branch means the focus is outside an
          // editable field and the cashier intends a cart-level
          // undo. The handler is always called when wired; it
          // owns the "nothing to undo" toast / success toast.
          if (onUndo && !behindDialog) {
            event.preventDefault();
            onUndo();
          }
          return;
        }

        return;
      }

      if (event.altKey) {
        // The letter the operator MEANT: label semantics first,
        // physical-key fallback only for macOS Alt-composition. The
        // helper is the SAME one the catalogue matcher uses, so the
        // two matching systems cannot diverge (see lib/shortcuts).
        const letter = altChordLetter(event);

        if (letter === 'u' && isProductSearchOpen) {
          // Without a unit picker the key keeps its native meaning.
          if (focusProductUnitSelect()) event.preventDefault();
          return;
        }
        if (isProductSearchOpen || isPaymentModalOpen) {
          return;
        }

        // Blind close BEFORE the plain branches so Alt+Shift+C wins,
        // but only when actually wired: the shifted aliases of the
        // focus combos (Alt+Shift+P / Alt+Shift+D reaching the plain
        // handlers) are long-standing behavior and must survive.
        if (event.shiftKey && letter === 'c' && onOpenCashClose) {
          if (isEditableShortcutTarget(target) || hasOpenModalDialog()) return;
          event.preventDefault();
          onOpenCashClose();
          return;
        }

        if (letter === 'p') {
          if (!canOpenSearch) return;
          event.preventDefault();
          focusProductInput();
        } else if (letter === 'c' && selectedItemKey) {
          event.preventDefault();
          focusQuantityInput(selectedItemKey);
        } else if (letter === 'd' && selectedItemKey) {
          event.preventDefault();
          focusDiscountInput(selectedItemKey);
        } else if (!event.shiftKey) {
          // State-mutating register combos: unlike the focus jumps
          // above, these change data, so they respect the SAME guard
          // policy as the global shortcuts — never from an editable
          // field (macOS dead-key composition included: typing 'ñ'
          // is Alt+N) and never through an open dialog.
          if (isEditableShortcutTarget(target) || hasOpenModalDialog()) return;
          if (letter === 'n' && onNewSale) {
            event.preventDefault();
            onNewSale();
          } else if (letter === 'a' && onOpenCashSession) {
            event.preventDefault();
            onOpenCashSession();
          } else if (letter === 'm' && onOpenCashMovement) {
            event.preventDefault();
            onOpenCashMovement();
          }
        }

        return;
      }

      if (event.key === 'F2') {
        // F2 fast-cash. Active both with the modal open
        // and closed; the caller decides whether to open the modal
        // (closed-state) or re-apply exact cash on top of the
        // form (open-state). Suppressed inside the product search
        // overlay so the cashier does not jump out of mid-search.
        // the page-level search input is whitelisted (see
        // isSalesSearchInput above): the cashier's natural focus
        // after a scan is there, and F2 should still fire.
        if (isProductSearchOpen) {
          return;
        }
        if (!isPaymentModalOpen && !isSalesSearchInput && isEditableShortcutTarget(event.target)) {
          return;
        }
        if (onFastCash && !behindDialog) {
          event.preventDefault();
          onFastCash();
        }
        return;
      }

      if (event.key === 'F5') {
        if (!canOpenSearch || isPaymentModalOpen || isProductSearchOpen || behindDialog) {
          return;
        }

        event.preventDefault();
        onOpenSearch();
        return;
      }

      if (event.key === 'F9') {
        // The open sheet closes on F9 first; React can commit that close before this listener runs.
        if (event.defaultPrevented) return;
        if (!onOpenIncident || isPaymentModalOpen || isProductSearchOpen) return;
        if (hasOpenModalDialog()) return;
        event.preventDefault();
        onOpenIncident();
        return;
      }

      if (event.key === 'F1') {
        // The product search dialog owns the keyboard: charging from behind it would stack the drawer.
        if (behindDialog || isProductSearchOpen) return;
        event.preventDefault();

        if (isPaymentModalOpen) {
          focusPaymentForm();
        } else if (canCharge) {
          onOpenPayment();
        }

        return;
      }

      if (isPaymentModalOpen || isProductSearchOpen) {
        return;
      }

      if (
        event.key === 'Delete' &&
        selectedItemKey &&
        !behindDialog &&
        !isEditableShortcutTarget(event.target)
      ) {
        event.preventDefault();
        onRemoveSelectedItem(selectedItemKey);
      }
    };

    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [
    canCharge,
    canOpenSearch,
    canSuspend,
    canToggleSuspendedPanel,
    focusDiscountInput,
    focusProductInput,
    focusQuantityInput,
    isPaymentModalOpen,
    isProductSearchOpen,
    onOpenPayment,
    onOpenSearch,
    onRemoveSelectedItem,
    onReprintSelectedHistoryRow,
    onSuspend,
    onToggleSuspendedPanel,
    onUndo,
    onFastCash,
    onNewSale,
    onOpenCashSession,
    onOpenCashMovement,
    onOpenCashClose,
    onOpenIncident,
    selectedItemKey,
  ]);
}
