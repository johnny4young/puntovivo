ALTER TABLE `promotions` ADD `combine_category_products` integer DEFAULT false NOT NULL;--> statement-breakpoint
ALTER TABLE `sales` ADD `price_includes_tax` integer;