import type { Ref } from 'react';

/** Hands a node to a ref the caller owns, whichever form it takes. */
export function assignRef<T>(ref: Ref<T> | undefined, value: T | null) {
  if (typeof ref === 'function') ref(value);
  else if (ref) ref.current = value;
}
