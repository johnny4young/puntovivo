import { createContext, useContext } from 'react';
import { useLocation } from 'react-router';
import { useMediaQuery } from '@/hooks/useMediaQuery';

/** Real till screens: wide enough for two columns, too short or narrow for the full shell. Mirrors `till:` in theme.css. */
export const TILL_QUERY =
  '(min-width: 1024px) and (min-height: 600px) and (max-height: 899.98px), (min-width: 1024px) and (max-width: 1279.98px) and (min-height: 600px)';

/** True where the register layout is the short one. */
export function useTillScreen(): boolean {
  return useMediaQuery(TILL_QUERY);
}

/** True while the register owns the shell: one top row, navigation behind the menu key. */
export function useTillShell(): boolean {
  const { pathname } = useLocation();
  return useTillScreen() && pathname === '/sales';
}

/** The header element that hosts the register strip; null outside the till shell. */
export const TillStripSlot = createContext<HTMLElement | null>(null);

export function useTillStripSlot(): HTMLElement | null {
  return useContext(TillStripSlot);
}
