-- Deliveries kept a copy of the recipient's name, phone and address after the customer was
-- anonymized; scrub it once, idempotently. Open deliveries still need the address: they are
-- scrubbed when they close.
UPDATE `delivery_orders`
SET
	`customer_name` = '—',
	`customer_phone` = NULL,
	`address` = '—',
	`address_notes` = NULL,
	`updated_at` = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE `status` IN ('delivered', 'cancelled')
AND `customer_id` IN (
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
