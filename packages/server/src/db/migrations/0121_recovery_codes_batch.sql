PRAGMA foreign_keys=OFF;--> statement-breakpoint
CREATE TABLE `__new_account_recovery_codes` (
	`id` text PRIMARY KEY NOT NULL,
	`user_id` text NOT NULL,
	`tenant_id` text NOT NULL,
	`code_hash` text NOT NULL,
	`created_at` text DEFAULT (datetime('now')) NOT NULL,
	`confirmed_at` text,
	FOREIGN KEY (`user_id`) REFERENCES `users`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action
);
--> statement-breakpoint
INSERT INTO `__new_account_recovery_codes`("id", "user_id", "tenant_id", "code_hash", "created_at", "confirmed_at") SELECT 'legacy-' || "user_id", "user_id", "tenant_id", "code_hash", "created_at", "created_at" FROM `account_recovery_codes`;--> statement-breakpoint
DROP TABLE `account_recovery_codes`;--> statement-breakpoint
ALTER TABLE `__new_account_recovery_codes` RENAME TO `account_recovery_codes`;--> statement-breakpoint
PRAGMA foreign_keys=ON;--> statement-breakpoint
CREATE INDEX `idx_account_recovery_codes_user` ON `account_recovery_codes` (`user_id`);--> statement-breakpoint
CREATE INDEX `idx_account_recovery_codes_tenant` ON `account_recovery_codes` (`tenant_id`);