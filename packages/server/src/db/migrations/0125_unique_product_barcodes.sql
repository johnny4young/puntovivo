CREATE TABLE `pending_audit_chain_rows` (
	`id` text PRIMARY KEY NOT NULL,
	`tenant_id` text NOT NULL,
	`actor_id` text NOT NULL,
	`action` text NOT NULL,
	`resource_type` text NOT NULL,
	`resource_id` text NOT NULL,
	`before` text,
	`after` text,
	`metadata` text,
	`created_at` text NOT NULL,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action
);
--> statement-breakpoint
CREATE TABLE `pending_product_sync` (
	`product_id` text PRIMARY KEY NOT NULL,
	`tenant_id` text NOT NULL,
	FOREIGN KEY (`product_id`) REFERENCES `products`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action
);
--> statement-breakpoint
-- Remember every stored code first, so the audit rows and version bumps at the end
-- cover exactly the rows this migration changes.
CREATE TEMP TABLE `barcodes_before_0125` AS
SELECT 'product' AS `kind`, `id`, `id` AS `product_id`, NULL AS `unit_id`, `barcode`
FROM `products` WHERE `barcode` IS NOT NULL
UNION ALL
SELECT 'packaging', `id`, `product_id`, `unit_id`, `barcode`
FROM `unit_x_product` WHERE `barcode` IS NOT NULL;--> statement-breakpoint
-- Active rows keep the code the scanner resolves today; every other active
-- holder loses it. Inactive products keep their codes. The trim set matches
-- JavaScript String.prototype.trim, which the write path uses.
UPDATE `products` SET `barcode` = NULL WHERE `barcode` IS NOT NULL AND trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279)) = '';--> statement-breakpoint
-- A padded product code never scans. It must not take the code from the packaging
-- the scan resolves today, unless that is the product's own base presentation.
UPDATE `products`
SET `barcode` = NULL
WHERE `id` IN (
	SELECT `padded`.`id`
	FROM `products` AS `padded`
	INNER JOIN (
		SELECT `own`.`tenant_id`, `packaging`.`barcode`, `packaging`.`product_id`, `packaging`.`is_base`,
			ROW_NUMBER() OVER (
				PARTITION BY `own`.`tenant_id`, `packaging`.`barcode`
				ORDER BY `packaging`.`is_base` DESC, `packaging`.`unit_id` ASC, `packaging`.`product_id` ASC
			) AS `rn`
		FROM `unit_x_product` AS `packaging`
		INNER JOIN `products` AS `own` ON `own`.`id` = `packaging`.`product_id` AND `own`.`is_active` = 1
		WHERE `packaging`.`barcode` IS NOT NULL
	) AS `scanned`
		ON `scanned`.`rn` = 1
		AND `scanned`.`tenant_id` = `padded`.`tenant_id`
		AND `scanned`.`barcode` = trim(`padded`.`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279))
	WHERE `padded`.`is_active` = 1
		AND `padded`.`barcode` != trim(`padded`.`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279))
		AND (`scanned`.`product_id` != `padded`.`id` OR `scanned`.`is_base` = 0)
);--> statement-breakpoint
UPDATE `products`
SET `barcode` = NULL
WHERE `id` IN (
	SELECT `id` FROM (
		SELECT `id`,
			ROW_NUMBER() OVER (
				PARTITION BY `tenant_id`, trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279))
				ORDER BY (`barcode` = trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279))) DESC, `rowid` ASC
			) AS `rn`
		FROM `products`
		WHERE `barcode` IS NOT NULL AND `is_active` = 1
	)
	WHERE `rn` > 1
);--> statement-breakpoint
UPDATE `products` SET `barcode` = trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279)) WHERE `barcode` IS NOT NULL AND `barcode` != trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279));--> statement-breakpoint
UPDATE `unit_x_product` SET `barcode` = NULL WHERE `barcode` IS NOT NULL AND trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279)) = '';--> statement-breakpoint
UPDATE `unit_x_product`
SET `barcode` = NULL
WHERE `id` IN (
	SELECT `packaging`.`id`
	FROM `unit_x_product` AS `packaging`
	INNER JOIN `products` AS `own` ON `own`.`id` = `packaging`.`product_id` AND `own`.`is_active` = 1
	INNER JOIN `products` AS `owner`
		ON `owner`.`tenant_id` = `own`.`tenant_id`
		AND `owner`.`is_active` = 1
		AND `owner`.`barcode` = trim(`packaging`.`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279))
	WHERE `owner`.`id` != `own`.`id` OR `packaging`.`is_base` = 0
);--> statement-breakpoint
UPDATE `unit_x_product`
SET `barcode` = NULL
WHERE `id` IN (
	SELECT `id` FROM (
		SELECT `packaging`.`id` AS `id`,
			ROW_NUMBER() OVER (
				PARTITION BY `own`.`tenant_id`, trim(`packaging`.`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279))
				ORDER BY (`packaging`.`barcode` = trim(`packaging`.`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279))) DESC,
					`packaging`.`is_base` DESC,
					`packaging`.`unit_id` ASC,
					`packaging`.`product_id` ASC
			) AS `rn`
		FROM `unit_x_product` AS `packaging`
		INNER JOIN `products` AS `own` ON `own`.`id` = `packaging`.`product_id` AND `own`.`is_active` = 1
		WHERE `packaging`.`barcode` IS NOT NULL
	)
	WHERE `rn` > 1
);--> statement-breakpoint
UPDATE `unit_x_product` SET `barcode` = trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279)) WHERE `barcode` IS NOT NULL AND `barcode` != trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279));--> statement-breakpoint
-- One audit row per cleared code; a blank value held no code. The row goes to an
-- admin because actor_id requires a real user of the tenant. SQL cannot compute the
-- audit hash chain, so the next server boot links exactly the rows recorded here.
INSERT INTO `pending_audit_chain_rows` (`id`, `tenant_id`, `actor_id`, `action`, `resource_type`, `resource_id`, `before`, `after`, `metadata`, `created_at`)
SELECT
	'0125_unique_product_barcodes:' || `old`.`kind` || ':' || `old`.`id` AS `id`,
	`product`.`tenant_id` AS `tenant_id`,
	`actor`.`id` AS `actor_id`,
	'product.update' AS `action`,
	'product' AS `resource_type`,
	`product`.`id` AS `resource_id`,
	json_object('barcode', `old`.`barcode`) AS `before`,
	json_object('barcode', NULL) AS `after`,
	CASE `old`.`kind`
		WHEN 'packaging' THEN json_object('name', `product`.`name`, 'source', 'migration', 'migration', '0125_unique_product_barcodes', 'reason', 'duplicate_active_barcode', 'packagingId', `old`.`id`, 'unitId', `old`.`unit_id`)
		ELSE json_object('name', `product`.`name`, 'source', 'migration', 'migration', '0125_unique_product_barcodes', 'reason', 'duplicate_active_barcode')
	END AS `metadata`,
	strftime('%Y-%m-%dT%H:%M:%fZ', 'now') AS `created_at`
FROM `barcodes_before_0125` AS `old`
INNER JOIN `products` AS `product` ON `product`.`id` = `old`.`product_id`
LEFT JOIN `unit_x_product` AS `packaging` ON `old`.`kind` = 'packaging' AND `packaging`.`id` = `old`.`id`
INNER JOIN `users` AS `actor` ON `actor`.`id` = (
	SELECT `id` FROM `users`
	WHERE `tenant_id` = `product`.`tenant_id`
	ORDER BY (`role` = 'admin') DESC, `is_active` DESC, `created_at` ASC, `id` ASC
	LIMIT 1
)
WHERE CASE `old`.`kind` WHEN 'packaging' THEN `packaging`.`barcode` ELSE `product`.`barcode` END IS NULL
	AND trim(`old`.`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279)) != '';--> statement-breakpoint
INSERT INTO `audit_logs` (`id`, `tenant_id`, `actor_id`, `action`, `resource_type`, `resource_id`, `before`, `after`, `metadata`, `created_at`)
SELECT `id`, `tenant_id`, `actor_id`, `action`, `resource_type`, `resource_id`, `before`, `after`, `metadata`, `created_at`
FROM `pending_audit_chain_rows`
WHERE `id` >= '0125_unique_product_barcodes:' AND `id` < '0125_unique_product_barcodes;';--> statement-breakpoint
UPDATE `unit_x_product`
SET `updated_at` = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE `id` IN (
	SELECT `old`.`id`
	FROM `barcodes_before_0125` AS `old`
	INNER JOIN `unit_x_product` AS `packaging` ON `packaging`.`id` = `old`.`id`
	WHERE `old`.`kind` = 'packaging' AND `packaging`.`barcode` IS NOT `old`.`barcode`
);--> statement-breakpoint
-- A packaging edit is versioned through its product, as in a normal product save. The
-- next server boot queues these products for sync.
INSERT OR IGNORE INTO `pending_product_sync` (`product_id`, `tenant_id`)
SELECT DISTINCT `product`.`id`, `product`.`tenant_id`
FROM `barcodes_before_0125` AS `old`
INNER JOIN `products` AS `product` ON `product`.`id` = `old`.`product_id`
LEFT JOIN `unit_x_product` AS `packaging` ON `old`.`kind` = 'packaging' AND `packaging`.`id` = `old`.`id`
WHERE CASE `old`.`kind` WHEN 'packaging' THEN `packaging`.`barcode` ELSE `product`.`barcode` END IS NOT `old`.`barcode`;--> statement-breakpoint
UPDATE `products`
SET `version` = `version` + 1,
	`sync_version` = COALESCE(`sync_version`, 0) + 1,
	`sync_status` = 'pending',
	`updated_at` = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE `id` IN (
	SELECT `old`.`product_id`
	FROM `barcodes_before_0125` AS `old`
	INNER JOIN `products` AS `product` ON `product`.`id` = `old`.`product_id`
	LEFT JOIN `unit_x_product` AS `packaging` ON `old`.`kind` = 'packaging' AND `packaging`.`id` = `old`.`id`
	WHERE CASE `old`.`kind` WHEN 'packaging' THEN `packaging`.`barcode` ELSE `product`.`barcode` END IS NOT `old`.`barcode`
);--> statement-breakpoint
DROP TABLE temp.`barcodes_before_0125`;--> statement-breakpoint
CREATE UNIQUE INDEX `idx_products_tenant_active_barcode` ON `products` (`tenant_id`,`barcode`) WHERE "products"."barcode" is not null and "products"."is_active" = 1;