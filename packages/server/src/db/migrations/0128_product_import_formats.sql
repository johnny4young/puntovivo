CREATE TABLE `product_import_formats` (
	`id` text PRIMARY KEY NOT NULL,
	`tenant_id` text NOT NULL,
	`name` text NOT NULL,
	`normalized_name` text NOT NULL,
	`mapping` text NOT NULL,
	`signature` text NOT NULL,
	`decimal_format` text DEFAULT 'auto' NOT NULL,
	`version` integer DEFAULT 0 NOT NULL,
	`created_by` text NOT NULL,
	`updated_by` text,
	`created_at` text DEFAULT (datetime('now')) NOT NULL,
	`updated_at` text DEFAULT (datetime('now')) NOT NULL,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`created_by`) REFERENCES `users`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`updated_by`) REFERENCES `users`(`id`) ON UPDATE no action ON DELETE no action,
	CONSTRAINT "chk_product_import_formats_name_nonempty" CHECK(length(trim("product_import_formats"."name")) > 0),
	CONSTRAINT "chk_product_import_formats_decimal_format" CHECK("product_import_formats"."decimal_format" IN ('auto', 'dot', 'comma')),
	CONSTRAINT "chk_product_import_formats_version_nonneg" CHECK("product_import_formats"."version" >= 0)
);
--> statement-breakpoint
CREATE UNIQUE INDEX `idx_product_import_formats_tenant_name` ON `product_import_formats` (`tenant_id`,`normalized_name`);