ALTER TABLE `account_recovery_codes` ADD `kind` text DEFAULT 'standard' NOT NULL;--> statement-breakpoint
ALTER TABLE `account_recovery_codes` ADD `expires_at` text;--> statement-breakpoint
ALTER TABLE `user_password_metadata` ADD `emergency_recovery_notice_at` text;