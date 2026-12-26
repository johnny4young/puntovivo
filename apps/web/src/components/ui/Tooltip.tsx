import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type ElementType,
  type FocusEvent,
  type PointerEvent,
  type ReactElement,
  type ReactNode,
  type Ref,
} from 'react';
import { assignRef } from './assignRef';
import { Popover, type PopoverPlacement } from './Popover';

export interface TooltipProps {
  /** Short clarification of what the control does. Nothing renders when empty. */
  content: ReactNode;
  /** Keyboard shortcut shown next to the text, for example F2. */
  shortcut?: string | undefined;
  side?: Extract<PopoverPlacement, 'top' | 'bottom' | 'left' | 'right'> | undefined;
  /** A single element that forwards its ref and pointer, focus and key handlers. */
  children: ReactElement;
}

type TriggerProps = {
  ref?: Ref<HTMLElement> | undefined;
  'aria-label'?: string | undefined;
  'aria-describedby'?: string | undefined;
  onPointerEnter?: (event: PointerEvent<HTMLElement>) => void | undefined;
  onPointerLeave?: (event: PointerEvent<HTMLElement>) => void | undefined;
  onPointerDown?: (event: PointerEvent<HTMLElement>) => void | undefined;
  onFocus?: (event: FocusEvent<HTMLElement>) => void | undefined;
  onBlur?: (event: FocusEvent<HTMLElement>) => void | undefined;
};

const SHOW_DELAY_MS = 450;
const HIDE_DELAY_MS = 90;
const WARM_WINDOW_MS = 400;

// Moving across a toolbar shows the next tooltip at once after the first one opened.
let lastClosedAt = 0;

// Only focus that Tab brings opens a hint; a dialog moving focus on its own stays quiet.
let tabbing = false;
if (typeof document !== 'undefined') {
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key !== 'Tab') return;
    tabbing = true;
    // Tab moves focus within this task, so the flag never outlives it.
    window.setTimeout(() => (tabbing = false), 0);
  };
  document.addEventListener('keydown', onKeyDown, true);
}

function isInSight(control: HTMLElement, scroller: Node) {
  const box = control.getBoundingClientRect();
  const view =
    scroller instanceof Element && scroller !== document.documentElement
      ? scroller.getBoundingClientRect()
      : new DOMRect(0, 0, window.innerWidth, window.innerHeight);
  return (
    box.bottom >= view.top &&
    box.top <= view.bottom &&
    box.right >= view.left &&
    box.left <= view.right
  );
}

/**
 * Hover and keyboard-focus hint for a control. It replaces the native title
 * attribute: it appears on focus, stays while the pointer rests on it and
 * closes with Escape. The bubble is a sibling of the control, so space its
 * container with gap: space-x and space-y would shift the control on hover.
 */
export function Tooltip({ content, shortcut, side = 'top', children }: TooltipProps) {
  const id = useId();
  const anchorRef = useRef<HTMLElement | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const [open, setOpen] = useState(false);
  const trigger = children as ReactElement<TriggerProps>;
  const childProps = trigger.props;
  const childRef = childProps.ref;
  const Trigger = trigger.type as ElementType;

  const clear = () => window.clearTimeout(timer.current);
  const show = (delay: number) => {
    clear();
    // Focus opens in the same tick, so only a resting pointer waits on a timer.
    if (delay === 0) setOpen(true);
    else timer.current = window.setTimeout(() => setOpen(true), delay);
  };
  const hide = useCallback((delay = 0) => {
    window.clearTimeout(timer.current);
    const close = () => {
      setOpen(wasOpen => {
        if (wasOpen) lastClosedAt = Date.now();
        return false;
      });
    };
    if (delay > 0) timer.current = window.setTimeout(close, delay);
    else close();
  }, []);

  useEffect(() => () => window.clearTimeout(timer.current), []);

  useEffect(() => {
    if (!open) return;
    // The bubble follows its control, so only a control scrolled out of sight closes it.
    // Tab can open it before a smooth scroll has revealed the control.
    let seen = anchorRef.current !== null && isInSight(anchorRef.current, document);
    const onScroll = (event: Event) => {
      const anchor = anchorRef.current;
      if (!anchor || !(event.target instanceof Node) || !event.target.contains(anchor)) return;
      if (isInSight(anchor, event.target)) seen = true;
      else if (seen) hide();
    };
    window.addEventListener('scroll', onScroll, true);
    return () => window.removeEventListener('scroll', onScroll, true);
  }, [open, hide]);

  const setRef = useCallback(
    (node: HTMLElement | null) => {
      anchorRef.current = node;
      assignRef(childRef, node);
    },
    [childRef]
  );

  if (content === null || content === undefined || content === '' || content === false) {
    return children;
  }

  // A hint that repeats the accessible name would be announced twice.
  const repeatsName = typeof content === 'string' && content === childProps['aria-label'];

  return (
    <>
      <Trigger
        {...childProps}
        key={trigger.key}
        ref={setRef}
        aria-describedby={open && !repeatsName ? id : childProps['aria-describedby']}
        onPointerEnter={(event: PointerEvent<HTMLElement>) => {
          childProps.onPointerEnter?.(event);
          if (event.pointerType === 'touch') return;
          show(Date.now() - lastClosedAt < WARM_WINDOW_MS ? 0 : SHOW_DELAY_MS);
        }}
        onPointerLeave={(event: PointerEvent<HTMLElement>) => {
          childProps.onPointerLeave?.(event);
          if (open) hide(HIDE_DELAY_MS);
          else clear();
        }}
        onPointerDown={(event: PointerEvent<HTMLElement>) => {
          childProps.onPointerDown?.(event);
          hide();
        }}
        onFocus={(event: FocusEvent<HTMLElement>) => {
          childProps.onFocus?.(event);
          if (tabbing) show(0);
        }}
        onBlur={(event: FocusEvent<HTMLElement>) => {
          childProps.onBlur?.(event);
          hide();
        }}
      />
      <Popover
        id={id}
        role="tooltip"
        open={open}
        onOpenChange={next => !next && hide()}
        anchorRef={anchorRef}
        placement={side}
        hint
        className="pv-tooltip"
        onPointerEnter={clear}
        onPointerLeave={() => hide(HIDE_DELAY_MS)}
      >
        <span>{content}</span>
        {shortcut && <kbd className="pv-tooltip-kbd">{shortcut}</kbd>}
      </Popover>
    </>
  );
}
