ALTER TABLE `products` ADD `zero_cost_confirmed` integer DEFAULT false NOT NULL;--> statement-breakpoint
ALTER TABLE `sale_items` ADD `zero_cost_confirmed` integer DEFAULT false NOT NULL;