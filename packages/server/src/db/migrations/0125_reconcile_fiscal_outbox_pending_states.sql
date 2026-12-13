UPDATE `fiscal_outbox`
SET
  `status` = 'awaiting_confirmation',
  `attempts` = 0,
  `next_retry_at` = NULL,
  `claim_token` = NULL,
  `locked_at` = NULL,
  `updated_at` = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE
  `status` = 'accepted'
  AND `id` = (
    SELECT latest.`id`
    FROM `fiscal_outbox` latest
    WHERE latest.`fiscal_document_id` = `fiscal_outbox`.`fiscal_document_id`
      AND latest.`tenant_id` = `fiscal_outbox`.`tenant_id`
      AND latest.`status` = 'accepted'
    ORDER BY latest.`updated_at` DESC, latest.`created_at` DESC, latest.`id` DESC
    LIMIT 1
  )
  AND EXISTS (
    SELECT 1
    FROM `fiscal_documents` fd
    WHERE fd.`id` = `fiscal_outbox`.`fiscal_document_id`
      AND fd.`tenant_id` = `fiscal_outbox`.`tenant_id`
      AND fd.`status` = 'sent'
  )
  AND NOT EXISTS (
    SELECT 1
    FROM `fiscal_outbox` other
    WHERE other.`fiscal_document_id` = `fiscal_outbox`.`fiscal_document_id`
      AND other.`tenant_id` = `fiscal_outbox`.`tenant_id`
      AND other.`status` IN ('queued', 'submitting', 'awaiting_confirmation', 'contingency', 'retrying')
  );--> statement-breakpoint
UPDATE `fiscal_outbox`
SET
  `status` = 'contingency',
  `attempts` = 0,
  `next_retry_at` = NULL,
  `claim_token` = NULL,
  `locked_at` = NULL,
  `updated_at` = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE
  `status` = 'accepted'
  AND `id` = (
    SELECT latest.`id`
    FROM `fiscal_outbox` latest
    WHERE latest.`fiscal_document_id` = `fiscal_outbox`.`fiscal_document_id`
      AND latest.`tenant_id` = `fiscal_outbox`.`tenant_id`
      AND latest.`status` = 'accepted'
    ORDER BY latest.`updated_at` DESC, latest.`created_at` DESC, latest.`id` DESC
    LIMIT 1
  )
  AND EXISTS (
    SELECT 1
    FROM `fiscal_documents` fd
    WHERE fd.`id` = `fiscal_outbox`.`fiscal_document_id`
      AND fd.`tenant_id` = `fiscal_outbox`.`tenant_id`
      AND fd.`status` = 'contingency'
  )
  AND NOT EXISTS (
    SELECT 1
    FROM `fiscal_outbox` other
    WHERE other.`fiscal_document_id` = `fiscal_outbox`.`fiscal_document_id`
      AND other.`tenant_id` = `fiscal_outbox`.`tenant_id`
      AND other.`status` IN ('queued', 'submitting', 'awaiting_confirmation', 'contingency', 'retrying')
  );
