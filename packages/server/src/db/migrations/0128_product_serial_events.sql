CREATE TABLE `product_serial_events` (
	`id` text PRIMARY KEY NOT NULL,
	`tenant_id` text NOT NULL,
	`product_serial_id` text NOT NULL,
	`product_id` text NOT NULL,
	`site_id` text NOT NULL,
	`serial_number` text NOT NULL,
	`event_type` text NOT NULL,
	`previous_status` text,
	`next_status` text NOT NULL,
	`unit_cost` real DEFAULT 0 NOT NULL,
	`purchase_item_id` text,
	`reason` text,
	`actor_id` text,
	`occurred_at` text NOT NULL,
	`created_at` text DEFAULT (datetime('now')) NOT NULL,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`product_serial_id`) REFERENCES `product_serials`(`id`) ON UPDATE no action ON DELETE restrict,
	FOREIGN KEY (`product_id`) REFERENCES `products`(`id`) ON UPDATE no action ON DELETE restrict,
	FOREIGN KEY (`site_id`) REFERENCES `sites`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`purchase_item_id`) REFERENCES `purchase_items`(`id`) ON UPDATE no action ON DELETE restrict,
	FOREIGN KEY (`actor_id`) REFERENCES `users`(`id`) ON UPDATE no action ON DELETE no action,
	CONSTRAINT "chk_product_serial_events_unit_cost_nonneg" CHECK("product_serial_events"."unit_cost" >= 0),
	CONSTRAINT "chk_product_serial_events_unit_cost_2dec" CHECK(round("product_serial_events"."unit_cost", 2) = "product_serial_events"."unit_cost"),
	CONSTRAINT "chk_product_serial_events_type" CHECK("product_serial_events"."event_type" IN ('received', 'reactivated', 'returned_to_supplier', 'marked_defective')),
	CONSTRAINT "chk_product_serial_events_status" CHECK("product_serial_events"."next_status" IN ('in_stock', 'in_transit', 'reserved', 'sold', 'returned', 'returned_to_supplier', 'defective', 'missing') AND ("product_serial_events"."previous_status" IS NULL OR "product_serial_events"."previous_status" IN ('in_stock', 'in_transit', 'reserved', 'sold', 'returned', 'returned_to_supplier', 'defective', 'missing')))
);
--> statement-breakpoint
CREATE INDEX `idx_product_serial_events_tenant_serial` ON `product_serial_events` (`tenant_id`,`product_serial_id`,`occurred_at`);--> statement-breakpoint
CREATE INDEX `idx_product_serial_events_purchase_item` ON `product_serial_events` (`tenant_id`,`purchase_item_id`);--> statement-breakpoint
CREATE TRIGGER IF NOT EXISTS `product_serial_events_immutable_update`
BEFORE UPDATE ON `product_serial_events`
BEGIN
	SELECT RAISE(ABORT, 'product_serial_events is immutable');
END;--> statement-breakpoint
INSERT OR IGNORE INTO `product_serial_events` (
	`id`,
	`tenant_id`,
	`product_serial_id`,
	`product_id`,
	`site_id`,
	`serial_number`,
	`event_type`,
	`previous_status`,
	`next_status`,
	`unit_cost`,
	`purchase_item_id`,
	`reason`,
	`actor_id`,
	`occurred_at`,
	`created_at`
)
SELECT
	'backfill-rcpt-' || ps.`id`,
	ps.`tenant_id`,
	ps.`id`,
	ps.`product_id`,
	COALESCE(
		(SELECT p.`site_id`
		 FROM `purchase_items` pi
		 JOIN `purchases` p ON p.`id` = pi.`purchase_id`
		 WHERE pi.`id` = ps.`source_purchase_item_id`),
		(SELECT t.`from_site_id`
		 FROM `product_serial_transfers` pst
		 JOIN `transfer_order_items` toi ON toi.`id` = pst.`transfer_order_item_id`
		 JOIN `transfer_orders` t ON t.`id` = toi.`transfer_order_id`
		 WHERE pst.`product_serial_id` = ps.`id`
		 ORDER BY pst.`created_at` ASC, pst.`rowid` ASC
		 LIMIT 1),
		ps.`current_site_id`
	),
	ps.`serial_number`,
	'received',
	NULL,
	'in_stock',
	ps.`unit_cost`,
	ps.`source_purchase_item_id`,
	ps.`notes`,
	NULL,
	ps.`received_at`,
	ps.`received_at`
FROM `product_serials` ps;--> statement-breakpoint
INSERT OR IGNORE INTO `product_serial_events` (
	`id`,
	`tenant_id`,
	`product_serial_id`,
	`product_id`,
	`site_id`,
	`serial_number`,
	`event_type`,
	`previous_status`,
	`next_status`,
	`unit_cost`,
	`purchase_item_id`,
	`reason`,
	`actor_id`,
	`occurred_at`,
	`created_at`
)
SELECT
	'backfill-ret-' || ps.`id`,
	ps.`tenant_id`,
	ps.`id`,
	ps.`product_id`,
	ps.`current_site_id`,
	ps.`serial_number`,
	'returned_to_supplier',
	'in_stock',
	'returned_to_supplier',
	ps.`unit_cost`,
	ps.`source_purchase_item_id`,
	NULL,
	NULL,
	CASE WHEN ps.`updated_at` >= ps.`received_at` THEN ps.`updated_at` ELSE ps.`received_at` END,
	CASE WHEN ps.`updated_at` >= ps.`received_at` THEN ps.`updated_at` ELSE ps.`received_at` END
FROM `product_serials` ps
WHERE ps.`status` = 'returned_to_supplier';--> statement-breakpoint
INSERT OR IGNORE INTO `product_serial_events` (
	`id`,
	`tenant_id`,
	`product_serial_id`,
	`product_id`,
	`site_id`,
	`serial_number`,
	`event_type`,
	`previous_status`,
	`next_status`,
	`unit_cost`,
	`purchase_item_id`,
	`reason`,
	`actor_id`,
	`occurred_at`,
	`created_at`
)
SELECT
	'backfill-def-' || ps.`id`,
	ps.`tenant_id`,
	ps.`id`,
	ps.`product_id`,
	ps.`current_site_id`,
	ps.`serial_number`,
	'marked_defective',
	'in_stock',
	'defective',
	ps.`unit_cost`,
	ps.`source_purchase_item_id`,
	ps.`notes`,
	NULL,
	CASE WHEN ps.`updated_at` >= ps.`received_at` THEN ps.`updated_at` ELSE ps.`received_at` END,
	CASE WHEN ps.`updated_at` >= ps.`received_at` THEN ps.`updated_at` ELSE ps.`received_at` END
FROM `product_serials` ps
WHERE ps.`status` = 'defective';
