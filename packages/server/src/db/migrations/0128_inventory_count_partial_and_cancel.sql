ALTER TABLE `inventory_count_lines` ADD `status` text DEFAULT 'pending' NOT NULL;--> statement-breakpoint
ALTER TABLE `inventory_count_lines` ADD `recount_reason_code` text;--> statement-breakpoint
ALTER TABLE `inventory_count_lines` ADD `recount_reason` text;--> statement-breakpoint
ALTER TABLE `inventory_count_lines` ADD `approved_by` text REFERENCES users(id);--> statement-breakpoint
ALTER TABLE `inventory_count_lines` ADD `approved_at` text;--> statement-breakpoint
ALTER TABLE `inventory_count_sessions` ADD `cancellation_reason` text;--> statement-breakpoint
ALTER TABLE `inventory_count_sessions` ADD `cancelled_by` text REFERENCES users(id);--> statement-breakpoint
ALTER TABLE `inventory_count_sessions` ADD `cancelled_at` text;--> statement-breakpoint
UPDATE `inventory_count_lines`
SET `status` = 'approved',
    `approved_by` = (SELECT `approved_by` FROM `inventory_count_sessions` WHERE `id` = `inventory_count_lines`.`session_id`),
    `approved_at` = (SELECT `approved_at` FROM `inventory_count_sessions` WHERE `id` = `inventory_count_lines`.`session_id`)
WHERE `session_id` IN (SELECT `id` FROM `inventory_count_sessions` WHERE `status` = 'approved');