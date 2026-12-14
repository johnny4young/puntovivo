UPDATE `products` SET `barcode` = NULL WHERE `barcode` IS NOT NULL AND trim(`barcode`) = '';--> statement-breakpoint
UPDATE `products` SET `barcode` = trim(`barcode`) WHERE `barcode` IS NOT NULL AND `barcode` != trim(`barcode`);--> statement-breakpoint
UPDATE `products`
SET `barcode` = NULL
WHERE `barcode` IS NOT NULL
	AND `id` NOT IN (
		SELECT `id` FROM (
			SELECT `id`,
				ROW_NUMBER() OVER (
					PARTITION BY `tenant_id`, `barcode`
					ORDER BY COALESCE(`is_active`, 0) DESC, `id` ASC
				) AS `rn`
			FROM `products`
			WHERE `barcode` IS NOT NULL
		)
		WHERE `rn` = 1
	);--> statement-breakpoint
DROP INDEX IF EXISTS `idx_products_tenant_barcode`;--> statement-breakpoint
CREATE UNIQUE INDEX `idx_products_tenant_barcode` ON `products` (`tenant_id`,`barcode`) WHERE "products"."barcode" is not null;--> statement-breakpoint
UPDATE `unit_x_product` SET `barcode` = NULL WHERE `barcode` IS NOT NULL AND trim(`barcode`) = '';--> statement-breakpoint
UPDATE `unit_x_product` SET `barcode` = trim(`barcode`) WHERE `barcode` IS NOT NULL AND `barcode` != trim(`barcode`);--> statement-breakpoint
UPDATE `unit_x_product`
SET `barcode` = NULL
WHERE `barcode` IS NOT NULL
	AND `id` NOT IN (
		SELECT `id` FROM (
			SELECT `unit_x_product`.`id` AS `id`,
				ROW_NUMBER() OVER (
					PARTITION BY `products`.`tenant_id`, `unit_x_product`.`barcode`
					ORDER BY COALESCE(`products`.`is_active`, 0) DESC,
						`unit_x_product`.`is_base` DESC,
						`unit_x_product`.`unit_id` ASC,
						`unit_x_product`.`product_id` ASC,
						`unit_x_product`.`id` ASC
				) AS `rn`
			FROM `unit_x_product`
			INNER JOIN `products` ON `products`.`id` = `unit_x_product`.`product_id`
			WHERE `unit_x_product`.`barcode` IS NOT NULL
		)
		WHERE `rn` = 1
	);--> statement-breakpoint
UPDATE `unit_x_product`
SET `barcode` = NULL
WHERE `barcode` IS NOT NULL
	AND EXISTS (
		SELECT 1
		FROM `products` AS `own`
		INNER JOIN `products` AS `owner`
			ON `owner`.`tenant_id` = `own`.`tenant_id`
			AND `owner`.`barcode` = `unit_x_product`.`barcode`
		WHERE `own`.`id` = `unit_x_product`.`product_id`
			AND (
				`owner`.`id` != `unit_x_product`.`product_id`
				OR COALESCE(`unit_x_product`.`is_base`, 0) = 0
			)
	);--> statement-breakpoint
PRAGMA foreign_keys=OFF;--> statement-breakpoint
CREATE TABLE `__new_unit_x_product` (
	`id` text PRIMARY KEY NOT NULL,
	`tenant_id` text,
	`product_id` text NOT NULL,
	`unit_id` text NOT NULL,
	`equivalence` real DEFAULT 1 NOT NULL,
	`price` real DEFAULT 0 NOT NULL,
	`price2` real DEFAULT 0 NOT NULL,
	`price3` real DEFAULT 0 NOT NULL,
	`is_base` integer DEFAULT false NOT NULL,
	`barcode` text,
	`created_at` text DEFAULT (datetime('now')) NOT NULL,
	`updated_at` text DEFAULT (datetime('now')) NOT NULL,
	FOREIGN KEY (`tenant_id`) REFERENCES `tenants`(`id`) ON UPDATE no action ON DELETE no action,
	FOREIGN KEY (`product_id`) REFERENCES `products`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`unit_id`) REFERENCES `units`(`id`) ON UPDATE no action ON DELETE no action,
	CONSTRAINT "chk_unit_x_product_barcode_tenant" CHECK("__new_unit_x_product"."barcode" is null or "__new_unit_x_product"."tenant_id" is not null),
	CONSTRAINT "chk_unit_x_product_price_nonneg" CHECK("__new_unit_x_product"."price" >= 0),
	CONSTRAINT "chk_unit_x_product_price_2dec" CHECK(round("__new_unit_x_product"."price", 2) = "__new_unit_x_product"."price"),
	CONSTRAINT "chk_unit_x_product_price2_nonneg" CHECK("__new_unit_x_product"."price2" >= 0),
	CONSTRAINT "chk_unit_x_product_price2_2dec" CHECK(round("__new_unit_x_product"."price2", 2) = "__new_unit_x_product"."price2"),
	CONSTRAINT "chk_unit_x_product_price3_nonneg" CHECK("__new_unit_x_product"."price3" >= 0),
	CONSTRAINT "chk_unit_x_product_price3_2dec" CHECK(round("__new_unit_x_product"."price3", 2) = "__new_unit_x_product"."price3")
);
--> statement-breakpoint
INSERT INTO `__new_unit_x_product`("id", "tenant_id", "product_id", "unit_id", "equivalence", "price", "price2", "price3", "is_base", "barcode", "created_at", "updated_at") SELECT "id", (SELECT "products"."tenant_id" FROM "products" WHERE "products"."id" = "unit_x_product"."product_id"), "product_id", "unit_id", "equivalence", "price", "price2", "price3", "is_base", "barcode", "created_at", "updated_at" FROM `unit_x_product`;--> statement-breakpoint
DROP TABLE `unit_x_product`;--> statement-breakpoint
ALTER TABLE `__new_unit_x_product` RENAME TO `unit_x_product`;--> statement-breakpoint
PRAGMA foreign_keys=ON;--> statement-breakpoint
CREATE INDEX `idx_unit_x_product_product` ON `unit_x_product` (`product_id`);--> statement-breakpoint
CREATE INDEX `idx_unit_x_product_unit` ON `unit_x_product` (`unit_id`);--> statement-breakpoint
CREATE INDEX `idx_unit_x_product_barcode_product` ON `unit_x_product` (`barcode`,`product_id`);--> statement-breakpoint
CREATE UNIQUE INDEX `idx_unit_x_product_tenant_barcode` ON `unit_x_product` (`tenant_id`,`barcode`) WHERE "unit_x_product"."barcode" is not null;--> statement-breakpoint
CREATE UNIQUE INDEX `idx_unit_x_product_scope` ON `unit_x_product` (`product_id`,`unit_id`);
