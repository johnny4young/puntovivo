import { useState, useId, useRef, useEffect, forwardRef, type ReactNode, useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, Check, Search, X } from 'lucide-react';
import { cn } from '@/lib/utils';
import { Popover } from '@/components/ui/Popover';

export interface SelectOption {
  value: string | number;
  label: string;
  disabled?: boolean;
}

export interface SelectProps {
  /** Options to display */
  options: SelectOption[];
  /** Currently selected value */
  value?: string | number | null;
  /** Callback when selection changes */
  onChange?: (value: string | number | null) => void;
  /** Placeholder text when no selection */
  placeholder?: string;
  /** Label for the select */
  label?: string;
  /** Purpose announced before the trigger text when no visible label is rendered */
  'aria-label'?: string;
  /** Error message */
  error?: string;
  /** Enable search/filter functionality */
  searchable?: boolean;
  /** Allow clearing the selection */
  clearable?: boolean;
  /** Disabled state */
  disabled?: boolean;
  /** Name for form integration */
  name?: string;
  /** Custom class for the select button */
  className?: string;
  /** Wrapper class */
  wrapperClassName?: string;
  /** Custom render for options */
  renderOption?: (option: SelectOption) => ReactNode;
  /** Custom class for the trigger label text */
  triggerLabelClassName?: string;
}

export const Select = forwardRef<HTMLButtonElement, SelectProps>(
  (
    {
      options,
      value,
      onChange,
      // resolved below rather than defaulted to English here.
      placeholder,
      label,
      'aria-label': ariaLabel,
      error,
      searchable = false,
      clearable = false,
      disabled = false,
      name,
      className,
      wrapperClassName,
      renderOption,
      triggerLabelClassName,
    },
    ref
  ) => {
    const { t } = useTranslation('common');
    const triggerId = useId();
    const resolvedPlaceholder = placeholder ?? t('form.selectPlaceholder');
    const [isOpen, setIsOpen] = useState(false);
    const [searchTerm, setSearchTerm] = useState('');
    const [highlightedIndex, setHighlightedIndex] = useState(0);
    const listboxId = useId();
    const anchorRef = useRef<HTMLDivElement>(null);
    const typeahead = useRef({ text: '', at: 0 });
    const searchInputRef = useRef<HTMLInputElement>(null);
    const listRef = useRef<HTMLUListElement>(null);

    const selectedOption = options.find(opt => opt.value === value);
    const triggerText = selectedOption?.label || resolvedPlaceholder;
    const hasError = !!error;

    const filteredOptions = searchTerm
      ? options.filter(opt => opt.label.toLowerCase().includes(searchTerm.toLowerCase()))
      : options;

    const close = useCallback(() => {
      // Focus sitting in the search box would be lost with the popover; hand it back.
      const trigger = anchorRef.current?.querySelector<HTMLElement>('button');
      if (anchorRef.current?.contains(document.activeElement)) trigger?.focus();
      setIsOpen(false);
      setSearchTerm('');
      setHighlightedIndex(0);
    }, []);

    const open = useCallback(() => {
      const selectedIndex = options.findIndex(opt => opt.value === value);
      setHighlightedIndex(Math.max(selectedIndex, 0));
      setIsOpen(true);
    }, [options, value]);

    const handleSelect = useCallback(
      (option: SelectOption) => {
        if (option.disabled) return;
        onChange?.(option.value);
        close();
      },
      [onChange, close]
    );

    const handleClear = useCallback(
      (e: React.MouseEvent) => {
        e.stopPropagation();
        onChange?.(null);
      },
      [onChange]
    );

    const handleKeyDown = useCallback(
      (e: React.KeyboardEvent) => {
        // A claimed key, such as the Enter that ends a scan, is not for this field.
        if (disabled || e.defaultPrevented) return;
        const last = filteredOptions.length - 1;

        // Keys typed in quick succession build one search, spaces included.
        const now = Date.now();
        const typed = now - typeahead.current.at < 600 ? typeahead.current.text : '';
        const search = () => {
          e.preventDefault();
          const text = typed + e.key;
          typeahead.current = { text, at: now };
          const matchIndex = filteredOptions.findIndex(
            opt => !opt.disabled && opt.label.toLowerCase().startsWith(text.toLowerCase())
          );
          if (matchIndex !== -1) setHighlightedIndex(matchIndex);
        };
        if (/^(Arrow|Home$|End$)/.test(e.key)) typeahead.current = { text: '', at: 0 };

        switch (e.key) {
          case 'Enter':
          case ' ':
            // Space belongs to the search box while the user is typing a filter.
            if (e.key === ' ' && isOpen && searchable) return;
            if (e.key === ' ' && isOpen && typed) return search();
            e.preventDefault();
            if (isOpen && filteredOptions[highlightedIndex]) {
              handleSelect(filteredOptions[highlightedIndex]);
            } else {
              open();
            }
            break;
          case 'Tab':
            if (isOpen) close();
            break;
          case 'ArrowDown':
            e.preventDefault();
            if (!isOpen) open();
            else setHighlightedIndex(prev => Math.min(prev + 1, last));
            break;
          case 'ArrowUp':
            e.preventDefault();
            if (isOpen) setHighlightedIndex(prev => Math.max(prev - 1, 0));
            break;
          case 'Home':
          case 'End':
            if (!isOpen || searchable) return;
            e.preventDefault();
            setHighlightedIndex(e.key === 'Home' ? 0 : last);
            break;
          default:
            // A closed field ignores letters, so a stray key or a scan never changes it.
            if (!isOpen || searchable || e.key.length !== 1) return;
            if (e.ctrlKey || e.metaKey || e.altKey) return;
            search();
        }
      },
      [disabled, isOpen, searchable, filteredOptions, highlightedIndex, handleSelect, open, close]
    );

    // Focus search input when opened
    useEffect(() => {
      if (isOpen && searchable && searchInputRef.current) {
        searchInputRef.current.focus();
      }
    }, [isOpen, searchable]);

    // Scroll highlighted option into view
    useEffect(() => {
      if (isOpen && listRef.current) {
        const highlightedEl = listRef.current.children[highlightedIndex] as HTMLElement;
        if (highlightedEl) {
          highlightedEl.scrollIntoView({ block: 'nearest' });
        }
      }
    }, [highlightedIndex, isOpen]);

    return (
      <div className={cn('w-full', wrapperClassName)}>
        {label && (
          <label
            htmlFor={triggerId}
            className={cn(
              'label mb-2',
              hasError && 'text-danger-700',
              disabled && 'text-secondary-500'
            )}
          >
            {label}
          </label>
        )}

        <div className="relative" ref={anchorRef}>
          <button
            ref={ref}
            id={triggerId}
            // WCAG 2.5.3: the accessible name must contain the visible text.
            aria-label={!label && ariaLabel ? `${ariaLabel}: ${triggerText}` : undefined}
            type="button"
            name={name}
            disabled={disabled}
            onClick={() => !disabled && (isOpen ? close() : open())}
            onKeyDown={handleKeyDown}
            className={cn(
              'select-trigger flex items-center justify-between gap-2 text-left',
              hasError && 'border-danger-400 ring-danger-100/60',
              disabled && 'cursor-not-allowed',
              className
            )}
            aria-haspopup="listbox"
            aria-expanded={isOpen}
            aria-controls={isOpen ? listboxId : undefined}
            aria-activedescendant={
              isOpen && !searchable && filteredOptions[highlightedIndex]
                ? `${listboxId}-${highlightedIndex}`
                : undefined
            }
          >
            <span
              className={cn(
                'min-w-0 flex-1 truncate',
                !selectedOption && 'text-fg3',
                triggerLabelClassName
              )}
              title={selectedOption?.label ?? resolvedPlaceholder}
            >
              {triggerText}
            </span>

            <div className="flex shrink-0 items-center gap-1">
              {clearable && selectedOption && !disabled && (
                <span
                  role="button"
                  tabIndex={-1}
                  onClick={handleClear}
                  className="rounded-full p-0.5 text-secondary-400 transition-colors hover:bg-secondary-100 hover:text-secondary-700"
                >
                  <X className="h-4 w-4" />
                </span>
              )}
              <ChevronDown
                className={cn(
                  'h-4 w-4 text-secondary-400 transition-transform',
                  isOpen && 'rotate-180'
                )}
              />
            </div>
          </button>

          <Popover
            open={isOpen}
            onOpenChange={next => !next && close()}
            anchorRef={anchorRef}
            placement="bottom-start"
            matchAnchorWidth
            className="operator-popover overflow-hidden rounded-[14px] p-2"
          >
            <div onKeyDown={searchable ? handleKeyDown : undefined}>
              {searchable && (
                <div className="border-b border-line/70 px-1 pb-3 pt-1">
                  <div className="relative">
                    <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-secondary-400" />
                    <input
                      ref={searchInputRef}
                      type="text"
                      value={searchTerm}
                      onChange={e => {
                        setSearchTerm(e.target.value);
                        setHighlightedIndex(0);
                      }}
                      placeholder={t('table.searchPlaceholder')}
                      className="input h-10 pl-9"
                    />
                  </div>
                </div>
              )}

              <ul
                ref={listRef}
                id={listboxId}
                role="listbox"
                className="scrollbar-thin max-h-64 overflow-auto py-1.5"
              >
                {filteredOptions.length === 0 ? (
                  <li className="px-3 py-4 text-center text-sm text-secondary-500">
                    {t('status.noResults')}
                  </li>
                ) : (
                  filteredOptions.map((option, index) => (
                    <li
                      key={option.value}
                      id={`${listboxId}-${index}`}
                      role="option"
                      data-value={String(option.value)}
                      aria-selected={option.value === value}
                      onClick={() => handleSelect(option)}
                      className={cn(
                        'operator-option flex cursor-pointer items-center justify-between rounded-[10px] px-3 py-2.5 text-sm transition-colors',
                        option.value === value && 'bg-primary-50 text-primary-700',
                        option.value !== value &&
                          index === highlightedIndex &&
                          'bg-secondary-100/90',
                        option.value !== value &&
                          index !== highlightedIndex &&
                          'hover:bg-secondary-100/70',
                        option.disabled && 'cursor-not-allowed text-secondary-400'
                      )}
                    >
                      {renderOption ? renderOption(option) : option.label}
                      {option.value === value && <Check className="h-4 w-4 text-primary-600" />}
                    </li>
                  ))
                )}
              </ul>
            </div>
          </Popover>
        </div>

        {error && <p className="mt-2 text-sm text-danger-600">{error}</p>}
      </div>
    );
  }
);

Select.displayName = 'Select';
