ALTER TABLE `sale_items` ADD `unit_fiscal_factor` real CONSTRAINT "chk_sale_items_unit_fiscal_factor_positive" CHECK (`unit_fiscal_factor` IS NULL OR `unit_fiscal_factor` > 0);--> statement-breakpoint
ALTER TABLE `sale_return_items` ADD `unit_fiscal_factor` real CONSTRAINT "chk_sale_return_items_unit_fiscal_factor_positive" CHECK (`unit_fiscal_factor` IS NULL OR `unit_fiscal_factor` > 0);
