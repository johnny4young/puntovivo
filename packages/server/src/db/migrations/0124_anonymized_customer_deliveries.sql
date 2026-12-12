-- H-246: deliveries copied the recipient's name, phone and address from the customer.
-- Customers anonymized before this release kept that copy; scrub it once, idempotently.
UPDATE `delivery_orders`
SET
	`customer_name` = '—',
	`customer_phone` = NULL,
	`address` = '—',
	`address_notes` = NULL,
	`updated_at` = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE `customer_id` IN (
	SELECT `customers`.`id` FROM `customers`
	WHERE `customers`.`privacy_status` = 'anonymized'
		AND `customers`.`tenant_id` = `delivery_orders`.`tenant_id`
)
AND NOT (
	`customer_name` = '—'
	AND `customer_phone` IS NULL
	AND `address` = '—'
	AND `address_notes` IS NULL
);
