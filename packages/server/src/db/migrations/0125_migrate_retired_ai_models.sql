-- Reset tenants configured with retired Anthropic model IDs back to the provider default
-- and record the migrated id so the AI settings card can notify the administrator.
UPDATE `tenants`
SET `settings` = json_set(
  `settings`,
  '$.ai.retiredModelMigratedFrom',
  json_extract(`settings`, '$.ai.modelId'),
  '$.ai.modelId',
  json('null')
)
WHERE `settings` IS NOT NULL
  AND json_valid(`settings`) = 1
  AND (
    json_extract(`settings`, '$.ai.providerId') IS NULL
    OR json_extract(`settings`, '$.ai.providerId') = 'anthropic'
  )
  AND json_extract(`settings`, '$.ai.modelId') IN (
    'claude-sonnet-4-5-20250929',
    'claude-opus-4-1',
    'claude-opus-4-1-20250805'
  );
