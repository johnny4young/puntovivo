PRAGMA foreign_keys=OFF;--> statement-breakpoint
CREATE TABLE `__new_account_recovery_codes` (
	`id` text PRIMARY KEY NOT NULL,
	`user_id` text NOT NULL,
	`tenant_id` text NOT NULL,
	`code_hash` text NOT NULL,
	`kind` text DEFAULT 'standard' NOT NULL,
	`created_at` text DEFAULT (datetime('now')) NOT NULL,
	`confirmed_at` text,
	`expires_at` text,
	FOREIGN KEY (`user_id`) REFERENCES `users`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action,
	CONSTRAINT "chk_account_recovery_codes_kind" CHECK("__new_account_recovery_codes"."kind" IN ('standard', 'emergency')),
	CONSTRAINT "chk_account_recovery_codes_emergency_expiry" CHECK("__new_account_recovery_codes"."kind" <> 'emergency' OR "__new_account_recovery_codes"."expires_at" IS NOT NULL)
);
--> statement-breakpoint
INSERT INTO `__new_account_recovery_codes`("id", "user_id", "tenant_id", "code_hash", "kind", "created_at", "confirmed_at", "expires_at") SELECT "id", "user_id", "tenant_id", "code_hash", 'standard', "created_at", "confirmed_at", NULL FROM `account_recovery_codes`;--> statement-breakpoint
DROP TABLE `account_recovery_codes`;--> statement-breakpoint
ALTER TABLE `__new_account_recovery_codes` RENAME TO `account_recovery_codes`;--> statement-breakpoint
PRAGMA foreign_keys=ON;--> statement-breakpoint
CREATE INDEX `idx_account_recovery_codes_user` ON `account_recovery_codes` (`user_id`);--> statement-breakpoint
CREATE INDEX `idx_account_recovery_codes_tenant` ON `account_recovery_codes` (`tenant_id`);--> statement-breakpoint
ALTER TABLE `user_password_metadata` ADD `emergency_recovery_notice_at` text;