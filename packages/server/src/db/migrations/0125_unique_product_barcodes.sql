-- Active rows keep the code the scanner resolves today; every other active
-- holder loses it. Inactive products keep their codes. The trim set matches
-- JavaScript String.prototype.trim, which the write path uses.
UPDATE `products` SET `barcode` = NULL WHERE `barcode` IS NOT NULL AND trim(`barcode`, char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288,65279)) = '';--> statement-breakpoint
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
CREATE UNIQUE INDEX `idx_products_tenant_active_barcode` ON `products` (`tenant_id`,`barcode`) WHERE "products"."barcode" is not null and "products"."is_active" = 1;
