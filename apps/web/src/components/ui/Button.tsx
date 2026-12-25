import { forwardRef, type ButtonHTMLAttributes, type MouseEvent, type ReactNode } from 'react';
import type { VariantProps } from 'class-variance-authority';
import { Loader2 } from 'lucide-react';
import { cn } from '@/lib/utils';
import { buttonVariants } from './Button.variants';
import { Tooltip, type TooltipProps } from './Tooltip';

export interface ButtonProps
  extends ButtonHTMLAttributes<HTMLButtonElement>, VariantProps<typeof buttonVariants> {
  /** Shows a spinner and ignores presses while keeping the button focusable. */
  loading?: boolean;
  /**
   * Hint shown on hover and keyboard focus. Icon-only sizes fall back to
   * `title`, then `aria-label`; pass `false` to opt out.
   */
  tooltip?: ReactNode;
  /** Keyboard shortcut shown inside the tooltip. */
  shortcut?: string;
  tooltipSide?: TooltipProps['side'];
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(
  (
    {
      className,
      variant,
      size,
      type = 'button',
      loading = false,
      tooltip,
      shortcut,
      tooltipSide,
      title,
      onClick,
      children,
      ...props
    },
    ref
  ) => {
    const iconOnly = size === 'icon' || size === 'iconCompact';
    const hint = tooltip ?? (iconOnly ? (title ?? props['aria-label']) : undefined);
    const hasHint = hint !== undefined && hint !== null && hint !== false && hint !== '';

    const button = (
      <button
        ref={ref}
        type={type}
        // The custom hint replaces the native one; showing both would stack two bubbles.
        title={hasHint ? undefined : title}
        {...props}
        aria-label={props['aria-label'] ?? (hasHint && iconOnly ? title : undefined)}
        aria-busy={loading || undefined}
        aria-disabled={loading || props['aria-disabled']}
        data-loading={loading ? '' : undefined}
        className={cn(buttonVariants({ variant, size }), className)}
        onClick={(event: MouseEvent<HTMLButtonElement>) => {
          if (loading) {
            event.preventDefault();
            return;
          }
          onClick?.(event);
        }}
      >
        {loading && <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />}
        {loading && iconOnly ? null : children}
      </button>
    );

    if (!hasHint) return button;
    return (
      <Tooltip content={hint} shortcut={shortcut} side={tooltipSide}>
        {button}
      </Tooltip>
    );
  }
);

Button.displayName = 'Button';
