import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type HTMLAttributes,
  type RefObject,
} from 'react';
import { cn } from '@/lib/utils';

export type PopoverPlacement =
  'bottom' | 'bottom-start' | 'bottom-end' | 'top' | 'top-start' | 'top-end' | 'left' | 'right';

export interface PopoverProps extends HTMLAttributes<HTMLDivElement> {
  open: boolean;
  /** Called with false on Escape or a press outside the popover and its anchor. */
  onOpenChange?: (open: boolean) => void;
  anchorRef: RefObject<HTMLElement | null>;
  placement?: PopoverPlacement;
  /** Makes the popover at least as wide as its anchor. */
  matchAnchorWidth?: boolean;
  /** A hint leaves outside presses and the Escape key to whatever is behind it. */
  hint?: boolean;
}

const EXIT_MS = 160;
const GAP = 6;
const EDGE = 8;

const supportsTopLayer = () =>
  typeof HTMLElement !== 'undefined' && 'showPopover' in HTMLElement.prototype;
const supportsAnchor = () =>
  typeof CSS !== 'undefined' && !!CSS.supports?.('position-area: block-end');

// Several popovers can share one anchor, such as a menu button that also has a tooltip.
const anchorNames = new WeakMap<HTMLElement, Set<string>>();

function tether(anchor: HTMLElement, name: string) {
  const names = anchorNames.get(anchor) ?? new Set<string>();
  anchorNames.set(anchor, names);
  const write = () => {
    if (names.size > 0) anchor.style.setProperty('anchor-name', [...names].join(', '));
    else anchor.style.removeProperty('anchor-name');
  };
  names.add(name);
  write();
  return () => {
    names.delete(name);
    write();
  };
}

// Escape closes only the popover opened last, so nested ones unwind one at a time.
const escapeStack: symbol[] = [];

/** Places the popover with fixed coordinates where CSS anchor positioning is missing. */
function placeWithScript(
  el: HTMLElement,
  anchor: HTMLElement,
  placement: PopoverPlacement,
  matchAnchorWidth: boolean
) {
  const a = anchor.getBoundingClientRect();
  if (matchAnchorWidth) el.style.minWidth = `${a.width}px`;
  const w = el.offsetWidth;
  const h = el.offsetHeight;
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const [preferredSide, align = 'center'] = placement.split('-');
  let side = preferredSide;

  if (side === 'bottom' && a.bottom + GAP + h > vh && a.top - GAP - h >= 0) side = 'top';
  else if (side === 'top' && a.top - GAP - h < 0) side = 'bottom';
  else if (side === 'right' && a.right + GAP + w > vw && a.left - GAP - w >= 0) side = 'left';
  else if (side === 'left' && a.left - GAP - w < 0) side = 'right';

  let top: number;
  let left: number;
  if (side === 'top' || side === 'bottom') {
    top = side === 'bottom' ? a.bottom + GAP : a.top - GAP - h;
    if (align === 'start') left = a.left;
    else if (align === 'end') left = a.right - w;
    else left = a.left + (a.width - w) / 2;
  } else {
    left = side === 'right' ? a.right + GAP : a.left - GAP - w;
    top = a.top + (a.height - h) / 2;
  }
  el.style.left = `${Math.max(EDGE, Math.min(left, vw - w - EDGE))}px`;
  el.style.top = `${Math.max(EDGE, Math.min(top, vh - h - EDGE))}px`;
}

/**
 * Floating surface tethered to an anchor: tooltips, menus and pickers build on it.
 * It renders in place (so focus traps and form scopes still contain it) and is
 * promoted to the top layer where the Popover API exists, so no ancestor clips it.
 */
export function Popover({
  open,
  onOpenChange,
  anchorRef,
  placement = 'bottom-start',
  matchAnchorWidth = false,
  hint = false,
  className,
  style,
  children,
  ...rest
}: PopoverProps) {
  const ref = useRef<HTMLDivElement>(null);
  const anchorName = `--pv-anchor-${useId().replace(/[^a-zA-Z0-9]/g, '')}`;
  const topLayer = supportsTopLayer();
  // With a top layer the node outlives `open` by the exit transition.
  const [lingering, setLingering] = useState(open);
  if (open && !lingering) setLingering(true);
  const present = topLayer ? lingering : open;

  useEffect(() => {
    if (open || !lingering) return;
    const timer = window.setTimeout(() => setLingering(false), topLayer ? EXIT_MS : 0);
    return () => window.clearTimeout(timer);
  }, [open, lingering, topLayer]);

  // The anchor name lasts as long as the node, so the exit transition stays tethered.
  useLayoutEffect(() => {
    const anchor = anchorRef.current;
    if (!present || !anchor || !supportsAnchor()) return;
    return tether(anchor, anchorName);
  }, [present, anchorRef, anchorName]);

  useLayoutEffect(() => {
    const el = ref.current;
    const anchor = anchorRef.current;
    if (!el || !present) return;

    if (!open) {
      if (topLayer && el.matches(':popover-open')) el.hidePopover();
      return;
    }

    if (topLayer && !el.matches(':popover-open')) {
      try {
        el.showPopover();
      } catch {
        // A detached node cannot enter the top layer; the fixed fallback still shows it.
      }
    }
    if (supportsAnchor() || !anchor) return;

    const reposition = () => placeWithScript(el, anchor, placement, matchAnchorWidth);
    reposition();
    window.addEventListener('resize', reposition);
    window.addEventListener('scroll', reposition, true);
    return () => {
      window.removeEventListener('resize', reposition);
      window.removeEventListener('scroll', reposition, true);
    };
  }, [open, present, topLayer, anchorRef, placement, matchAnchorWidth]);

  useEffect(() => {
    if (!open || !onOpenChange) return;
    const token = Symbol('popover');
    if (!hint) escapeStack.push(token);
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (!hint) {
        if (escapeStack[escapeStack.length - 1] !== token) return;
        // Claim the key so an enclosing dialog stays open.
        event.preventDefault();
        event.stopPropagation();
      }
      onOpenChange(false);
    };
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (!target || ref.current?.contains(target) || anchorRef.current?.contains(target)) return;
      // A label presses its control next, and that press toggles the popover itself.
      const label = target instanceof Element ? target.closest('label') : null;
      if (label?.control && anchorRef.current?.contains(label.control)) return;
      onOpenChange(false);
    };
    document.addEventListener('keydown', onKeyDown, true);
    if (!hint) document.addEventListener('pointerdown', onPointerDown, true);
    return () => {
      const index = escapeStack.indexOf(token);
      if (index !== -1) escapeStack.splice(index, 1);
      document.removeEventListener('keydown', onKeyDown, true);
      document.removeEventListener('pointerdown', onPointerDown, true);
    };
  }, [open, onOpenChange, anchorRef, hint]);

  if (!present) return null;

  return (
    <div
      {...rest}
      ref={ref}
      {...(topLayer ? { popover: 'manual' } : {})}
      data-open={open ? '' : undefined}
      data-placement={placement}
      data-match-width={matchAnchorWidth ? '' : undefined}
      className={cn('pv-popover', className)}
      style={{ ...style, positionAnchor: anchorName } as CSSProperties}
    >
      {children}
    </div>
  );
}
