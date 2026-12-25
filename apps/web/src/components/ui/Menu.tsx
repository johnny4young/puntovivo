import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type ElementType,
  type KeyboardEvent,
  type MouseEvent,
  type ReactElement,
  type ReactNode,
  type Ref,
} from 'react';
import { Check } from 'lucide-react';
import { cn } from '@/lib/utils';
import { Popover, type PopoverPlacement } from './Popover';

const MenuContext = createContext<{ close: () => void } | null>(null);

type TriggerProps = {
  ref?: Ref<HTMLElement> | undefined;
  id?: string | undefined;
  disabled?: boolean | undefined;
  onClick?: (event: MouseEvent<HTMLElement>) => void | undefined;
  onKeyDown?: (event: KeyboardEvent<HTMLElement>) => void | undefined;
  'aria-haspopup'?: 'menu' | undefined;
  'aria-expanded'?: boolean | undefined;
  'data-state'?: 'open' | 'closed' | undefined;
};

export interface MenuProps {
  /** A single button that forwards its ref, click and keydown handlers. */
  trigger: ReactElement;
  children: ReactNode;
  placement?: PopoverPlacement;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  className?: string;
}

const ITEM_SELECTOR = '[role^="menuitem"]:not([disabled]):not([aria-disabled="true"])';

function assignRef<T>(ref: Ref<T> | undefined, value: T | null) {
  if (typeof ref === 'function') ref(value);
  else if (ref) ref.current = value;
}

/**
 * Action menu opened from a button: one tab stop, arrow keys, Home, End and
 * type-ahead inside, Escape back to the trigger.
 */
export function Menu({
  trigger,
  children,
  placement = 'bottom-end',
  open: controlledOpen,
  onOpenChange,
  className,
}: MenuProps) {
  const fallbackId = useId();
  const [uncontrolledOpen, setUncontrolledOpen] = useState(false);
  const open = controlledOpen ?? uncontrolledOpen;
  const triggerRef = useRef<HTMLElement | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const enterOnOpen = useRef(false);
  const triggerElement = trigger as ReactElement<TriggerProps>;
  const triggerProps = triggerElement.props;
  const triggerId = triggerProps.id ?? fallbackId;
  const childRef = triggerProps.ref;
  const Trigger = triggerElement.type as ElementType;

  const setOpen = useCallback(
    (next: boolean) => {
      setUncontrolledOpen(next);
      onOpenChange?.(next);
    },
    [onOpenChange]
  );

  const close = useCallback(
    (restoreFocus = true) => {
      setOpen(false);
      if (restoreFocus) triggerRef.current?.focus();
    },
    [setOpen]
  );

  const items = () =>
    Array.from(menuRef.current?.querySelectorAll<HTMLElement>(ITEM_SELECTOR) ?? []);

  useEffect(() => {
    if (!open || !enterOnOpen.current) return;
    enterOnOpen.current = false;
    items()[0]?.focus();
  }, [open]);

  const setRef = useCallback(
    (node: HTMLElement | null) => {
      triggerRef.current = node;
      assignRef(childRef, node);
    },
    [childRef]
  );

  const onMenuKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const list = items();
    const index = list.indexOf(document.activeElement as HTMLElement);
    let next: HTMLElement | undefined;
    if (event.key === 'ArrowDown') next = list[(index + 1) % list.length];
    else if (event.key === 'ArrowUp') next = list[(index - 1 + list.length) % list.length];
    else if (event.key === 'Home') next = list[0];
    else if (event.key === 'End') next = list[list.length - 1];
    else if (event.key === 'Tab') {
      // Tab leaves the menu instead of walking every command.
      close(false);
      return;
    } else if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
      const letter = event.key.toLocaleLowerCase();
      const ordered = [...list.slice(index + 1), ...list.slice(0, index + 1)];
      next = ordered.find(item => item.textContent?.trim().toLocaleLowerCase().startsWith(letter));
      if (!next) return;
    } else return;
    event.preventDefault();
    next?.focus();
  };

  return (
    <>
      <Trigger
        {...triggerProps}
        key={triggerElement.key}
        ref={setRef}
        id={triggerId}
        aria-haspopup="menu"
        aria-expanded={open}
        data-state={open ? 'open' : 'closed'}
        onClick={(event: MouseEvent<HTMLElement>) => {
          triggerProps.onClick?.(event);
          if (event.defaultPrevented) return;
          // A keyboard activation reports no pointer detail; only those enter the menu.
          enterOnOpen.current = !open && event.detail === 0;
          setOpen(!open);
        }}
        onKeyDown={(event: KeyboardEvent<HTMLElement>) => {
          triggerProps.onKeyDown?.(event);
          if (event.key !== 'ArrowDown' || triggerProps.disabled) return;
          event.preventDefault();
          if (open) items()[0]?.focus();
          else {
            enterOnOpen.current = true;
            setOpen(true);
          }
        }}
      />
      <Popover
        open={open}
        onOpenChange={next => !next && close(menuRef.current?.contains(document.activeElement))}
        anchorRef={triggerRef}
        placement={placement}
        className={cn('pv-menu', className)}
      >
        <MenuContext.Provider value={{ close }}>
          <div ref={menuRef} role="menu" aria-labelledby={triggerId} onKeyDown={onMenuKeyDown}>
            {children}
          </div>
        </MenuContext.Provider>
      </Popover>
    </>
  );
}

export interface MenuItemProps {
  children: ReactNode;
  onSelect?: () => void;
  icon?: ReactNode;
  /** Second line under the label. */
  description?: ReactNode;
  /** Trailing content such as a shortcut or a progress mark. */
  trailing?: ReactNode;
  disabled?: boolean;
  tone?: 'default' | 'danger';
}

export function MenuItem({
  children,
  onSelect,
  icon,
  description,
  trailing,
  disabled,
  tone = 'default',
}: MenuItemProps) {
  const menu = useContext(MenuContext);
  return (
    <button
      type="button"
      role="menuitem"
      tabIndex={-1}
      disabled={disabled}
      data-tone={tone === 'danger' ? 'danger' : undefined}
      className="pv-menu-item"
      onPointerMove={event => event.currentTarget.focus({ preventScroll: true })}
      onClick={() => {
        onSelect?.();
        menu?.close();
      }}
    >
      {icon && (
        <span className="pv-menu-item-icon" aria-hidden="true">
          {icon}
        </span>
      )}
      <span className="pv-menu-item-text">
        <span>{children}</span>
        {description && <span className="pv-menu-item-description">{description}</span>}
      </span>
      {trailing && <span className="pv-menu-item-trailing">{trailing}</span>}
    </button>
  );
}

export interface MenuCheckboxItemProps {
  children: ReactNode;
  checked: boolean;
  onCheckedChange: (checked: boolean) => void;
  disabled?: boolean;
}

/** Toggles in place and keeps the menu open, so several can change in one visit. */
export function MenuCheckboxItem({
  children,
  checked,
  onCheckedChange,
  disabled,
}: MenuCheckboxItemProps) {
  return (
    <button
      type="button"
      role="menuitemcheckbox"
      aria-checked={checked}
      tabIndex={-1}
      disabled={disabled}
      className="pv-menu-item"
      onPointerMove={event => event.currentTarget.focus({ preventScroll: true })}
      onClick={() => onCheckedChange(!checked)}
    >
      <span className="pv-menu-item-check" aria-hidden="true">
        {checked && <Check className="h-3.5 w-3.5" />}
      </span>
      <span className="pv-menu-item-text">{children}</span>
    </button>
  );
}

export function MenuLabel({ children }: { children: ReactNode }) {
  return <div className="pv-menu-label">{children}</div>;
}

export function MenuSeparator() {
  return <hr aria-hidden="true" className="pv-menu-separator" />;
}
