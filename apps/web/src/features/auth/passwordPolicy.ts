import type { TFunction } from 'i18next';
import {
  DEFAULT_PASSWORD_POLICY,
  getFirstPasswordViolation,
  normalizePasswordPolicy,
  PASSWORD_MAX_LENGTH,
  type PasswordPolicy,
  type PasswordRequirementKey,
} from '@puntovivo/shared/password-policy';

export {
  DEFAULT_PASSWORD_POLICY,
  normalizePasswordPolicy,
  type PasswordPolicy,
  type PasswordRequirementKey,
};

export function getPasswordRequirementKey(
  password: string,
  policy: PasswordPolicy = DEFAULT_PASSWORD_POLICY
): PasswordRequirementKey | null {
  return getFirstPasswordViolation(password, policy);
}

export function getPasswordRequirementMessage(
  password: string,
  translate: (key: PasswordRequirementKey, params?: Record<string, number>) => string,
  policy: PasswordPolicy = DEFAULT_PASSWORD_POLICY
): string | null {
  const requirementKey = getPasswordRequirementKey(password, policy);
  if (!requirementKey) return null;
  if (requirementKey === 'minLength') {
    return translate(requirementKey, { min: policy.minLength });
  }
  if (requirementKey === 'maxLength') {
    return translate(requirementKey, { max: PASSWORD_MAX_LENGTH });
  }
  return translate(requirementKey);
}

export function translatePasswordRequirement(
  t: TFunction,
  key: PasswordRequirementKey,
  params?: Record<string, number>
): string {
  return params ? t(`common:passwordPolicy.${key}`, params) : t(`common:passwordPolicy.${key}`);
}

function joinLocalizedList(items: string[], locale: string): string {
  if (items.length <= 1) return items[0] ?? '';
  if (typeof Intl !== 'undefined' && typeof Intl.ListFormat === 'function') {
    return new Intl.ListFormat(locale, { style: 'long', type: 'conjunction' }).format(items);
  }
  return items.join(', ');
}

/** Human-readable one-line summary of the active password policy rules. */
export function formatPasswordPolicyRequirements(
  policy: PasswordPolicy,
  t: TFunction,
  locale = 'es'
): string {
  const rules: string[] = [];
  if (policy.requireUppercase) rules.push(t('common:passwordPolicy.rules.uppercase'));
  if (policy.requireLowercase) rules.push(t('common:passwordPolicy.rules.lowercase'));
  if (policy.requireNumber) rules.push(t('common:passwordPolicy.rules.number'));
  if (policy.requireSpecialChar) rules.push(t('common:passwordPolicy.rules.specialCharacter'));

  if (rules.length === 0) {
    return t('common:passwordPolicy.summaryMinOnly', { min: policy.minLength });
  }

  return t('common:passwordPolicy.summaryWithRules', {
    min: policy.minLength,
    rules: joinLocalizedList(rules, locale),
  });
}

/**
 * When `AUTH_PASSWORD_POLICY` includes structured server details (e.g. during
 * code-based recovery where policy isn't revealed pre-verification), extract
 * the normalized policy so the UI can display the exact unmet requirements.
 */
export function extractServerPasswordPolicy(error: unknown): PasswordPolicy | null {
  if (!error || typeof error !== 'object') return null;
  const data = (error as { data?: unknown }).data;
  if (!data || typeof data !== 'object') return null;
  const errorDetails = (data as { errorDetails?: unknown }).errorDetails;
  if (!errorDetails || typeof errorDetails !== 'object') return null;
  const policy = (errorDetails as { policy?: unknown }).policy;
  if (!policy || typeof policy !== 'object' || Array.isArray(policy)) return null;
  return normalizePasswordPolicy(policy);
}
