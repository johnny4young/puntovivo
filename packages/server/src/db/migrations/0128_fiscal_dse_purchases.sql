CREATE TABLE `purchase_supplier_xmls` (
	`id` text PRIMARY KEY NOT NULL,
	`tenant_id` text NOT NULL,
	`purchase_id` text NOT NULL,
	`cufe` text NOT NULL,
	`payload` blob NOT NULL,
	`payload_hash` text NOT NULL,
	`size_bytes` integer NOT NULL,
	`uploaded_by` text NOT NULL,
	`created_at` text DEFAULT (datetime('now')) NOT NULL,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`purchase_id`) REFERENCES `purchases`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`uploaded_by`) REFERENCES `users`(`id`) ON UPDATE no action ON DELETE no action
);
--> statement-breakpoint
CREATE UNIQUE INDEX `idx_purchase_supplier_xmls_tenant_purchase` ON `purchase_supplier_xmls` (`tenant_id`,`purchase_id`);--> statement-breakpoint
PRAGMA foreign_keys=OFF;--> statement-breakpoint
CREATE TABLE `__new_fiscal_emission_intents` (
	`id` text PRIMARY KEY NOT NULL,
	`tenant_id` text NOT NULL,
	`source` text NOT NULL,
	`source_id` text NOT NULL,
	`sale_id` text,
	`purchase_id` text,
	`kind` text NOT NULL,
	`requested_by_user_id` text NOT NULL,
	`status` text DEFAULT 'queued' NOT NULL,
	`payload` text NOT NULL,
	`payload_version` integer DEFAULT 1 NOT NULL,
	`fiscal_document_id` text,
	`attempts` integer DEFAULT 0 NOT NULL,
	`next_retry_at` text,
	`last_error` text,
	`claim_token` text,
	`locked_at` text,
	`created_at` text DEFAULT (datetime('now')) NOT NULL,
	`updated_at` text DEFAULT (datetime('now')) NOT NULL,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`purchase_id`) REFERENCES `purchases`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`requested_by_user_id`) REFERENCES `users`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`fiscal_document_id`) REFERENCES `fiscal_documents`(`id`) ON UPDATE no action ON DELETE set null,
	CONSTRAINT "chk_fiscal_intents_origin_xor" CHECK(("__new_fiscal_emission_intents"."sale_id" IS NOT NULL AND "__new_fiscal_emission_intents"."purchase_id" IS NULL) OR ("__new_fiscal_emission_intents"."sale_id" IS NULL AND "__new_fiscal_emission_intents"."purchase_id" IS NOT NULL))
);
--> statement-breakpoint
INSERT INTO `__new_fiscal_emission_intents`("id", "tenant_id", "source", "source_id", "sale_id", "purchase_id", "kind", "requested_by_user_id", "status", "payload", "payload_version", "fiscal_document_id", "attempts", "next_retry_at", "last_error", "claim_token", "locked_at", "created_at", "updated_at") SELECT "id", "tenant_id", "source", "source_id", "sale_id", NULL, "kind", "requested_by_user_id", "status", "payload", "payload_version", "fiscal_document_id", "attempts", "next_retry_at", "last_error", "claim_token", "locked_at", "created_at", "updated_at" FROM `fiscal_emission_intents`;--> statement-breakpoint
DROP TABLE `fiscal_emission_intents`;--> statement-breakpoint
ALTER TABLE `__new_fiscal_emission_intents` RENAME TO `fiscal_emission_intents`;--> statement-breakpoint
PRAGMA foreign_keys=ON;--> statement-breakpoint
CREATE UNIQUE INDEX `idx_fiscal_intents_source` ON `fiscal_emission_intents` (`tenant_id`,`source`,`source_id`,`kind`);--> statement-breakpoint
CREATE INDEX `idx_fiscal_intents_tenant_status_retry` ON `fiscal_emission_intents` (`tenant_id`,`status`,`next_retry_at`);--> statement-breakpoint
CREATE INDEX `idx_fiscal_intents_document` ON `fiscal_emission_intents` (`fiscal_document_id`);--> statement-breakpoint
CREATE INDEX `idx_fiscal_intents_purchase` ON `fiscal_emission_intents` (`tenant_id`,`purchase_id`);--> statement-breakpoint
ALTER TABLE `fiscal_documents` ADD `purchase_id` text REFERENCES purchases(id);--> statement-breakpoint
CREATE INDEX `idx_fiscal_documents_purchase` ON `fiscal_documents` (`tenant_id`,`purchase_id`);--> statement-breakpoint
ALTER TABLE `providers` ADD `is_electronic_invoicer` integer;--> statement-breakpoint
ALTER TABLE `providers` ADD `tax_id_type_code` text;--> statement-breakpoint
ALTER TABLE `providers` ADD `tax_id_check_digit` text;--> statement-breakpoint
ALTER TABLE `providers` ADD `is_non_resident` integer DEFAULT false NOT NULL;--> statement-breakpoint
ALTER TABLE `providers` ADD `postal_code` text;--> statement-breakpoint
ALTER TABLE `providers` ADD `country_code` text;--> statement-breakpoint
ALTER TABLE `providers` ADD `person_type` text;--> statement-breakpoint
ALTER TABLE `purchases` ADD `supplier_cufe` text;--> statement-breakpoint
CREATE UNIQUE INDEX `idx_purchases_tenant_supplier_cufe` ON `purchases` (`tenant_id`,`supplier_cufe`) WHERE supplier_cufe IS NOT NULL AND status != 'voided';