-- The rows packages/server/src/db/catalog-seed.ts writes. rust-catalog-seed.test.ts keeps both equal.
INSERT OR IGNORE INTO currency_catalog (
  code, name_en, name_es, symbol, decimals, display_decimals
) VALUES
  ('COP', 'Colombian Peso', 'Peso colombiano', '$', 2, 0),
  ('USD', 'US Dollar', 'Dólar estadounidense', '$', 2, 2),
  ('MXN', 'Mexican Peso', 'Peso mexicano', '$', 2, 2),
  ('ARS', 'Argentine Peso', 'Peso argentino', '$', 2, 2),
  ('CLP', 'Chilean Peso', 'Peso chileno', '$', 0, 0),
  ('PEN', 'Peruvian Sol', 'Sol peruano', 'S/', 2, 2),
  ('VES', 'Venezuelan Sovereign Bolívar', 'Bolívar soberano', 'Bs. S', 2, 2),
  ('UYU', 'Uruguayan Peso', 'Peso uruguayo', '$U', 2, 2),
  ('PYG', 'Paraguayan Guaraní', 'Guaraní', '₲', 0, 0),
  ('BOB', 'Bolivian Boliviano', 'Boliviano', 'Bs', 2, 2),
  ('CRC', 'Costa Rican Colón', 'Colón costarricense', '₡', 2, 2),
  ('PAB', 'Panamanian Balboa', 'Balboa', 'B/.', 2, 2),
  ('GTQ', 'Guatemalan Quetzal', 'Quetzal', 'Q', 2, 2),
  ('HNL', 'Honduran Lempira', 'Lempira', 'L', 2, 2),
  ('NIO', 'Nicaraguan Córdoba', 'Córdoba', 'C$', 2, 2),
  ('DOP', 'Dominican Peso', 'Peso dominicano', 'RD$', 2, 2),
  ('CUP', 'Cuban Peso', 'Peso cubano', '$', 2, 2),
  ('BRL', 'Brazilian Real', 'Real', 'R$', 2, 2);
INSERT OR IGNORE INTO country_catalog (
  code, name_en, name_es, default_locale, general_locale, default_currency_code,
  additional_currency_codes, default_timezone, first_day_of_week, date_format_short,
  date_format_long, tax_id_types_hint, ui_locale_ready
) VALUES
  ('CO', 'Colombia', 'Colombia', 'es-CO', 'es', 'COP', '[]', 'America/Bogota', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["CC","NIT","CE","TI","PA"]', 1),
  ('US', 'United States', 'Estados Unidos', 'en-US', 'en', 'USD', '[]', 'America/New_York', 0, 'MM/dd/yyyy', 'MMMM d, yyyy', '["SSN","EIN"]', 1),
  ('MX', 'Mexico', 'México', 'es-MX', 'es', 'MXN', '[]', 'America/Mexico_City', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["RFC","CURP"]', 1),
  ('AR', 'Argentina', 'Argentina', 'es-AR', 'es', 'ARS', '[]', 'America/Argentina/Buenos_Aires', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["DNI","CUIT","CUIL"]', 1),
  ('CL', 'Chile', 'Chile', 'es-CL', 'es', 'CLP', '[]', 'America/Santiago', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["RUT"]', 1),
  ('PE', 'Peru', 'Perú', 'es-PE', 'es', 'PEN', '[]', 'America/Lima', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["DNI","RUC"]', 1),
  ('EC', 'Ecuador', 'Ecuador', 'es-EC', 'es', 'USD', '[]', 'America/Guayaquil', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["CI","RUC"]', 1),
  ('VE', 'Venezuela', 'Venezuela', 'es-VE', 'es', 'VES', '["USD"]', 'America/Caracas', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["V","E","J","G"]', 1),
  ('UY', 'Uruguay', 'Uruguay', 'es-UY', 'es', 'UYU', '[]', 'America/Montevideo', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["CI","RUT"]', 1),
  ('PY', 'Paraguay', 'Paraguay', 'es-PY', 'es', 'PYG', '[]', 'America/Asuncion', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["CI","RUC"]', 1),
  ('BO', 'Bolivia', 'Bolivia', 'es-BO', 'es', 'BOB', '[]', 'America/La_Paz', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["CI","NIT"]', 1),
  ('CR', 'Costa Rica', 'Costa Rica', 'es-CR', 'es', 'CRC', '[]', 'America/Costa_Rica', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["cedula","cedula_juridica"]', 1),
  ('PA', 'Panama', 'Panamá', 'es-PA', 'es', 'PAB', '["USD"]', 'America/Panama', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["cedula","RUC"]', 1),
  ('GT', 'Guatemala', 'Guatemala', 'es-GT', 'es', 'GTQ', '[]', 'America/Guatemala', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["DPI","NIT"]', 1),
  ('SV', 'El Salvador', 'El Salvador', 'es-SV', 'es', 'USD', '[]', 'America/El_Salvador', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["DUI","NIT"]', 1),
  ('HN', 'Honduras', 'Honduras', 'es-HN', 'es', 'HNL', '[]', 'America/Tegucigalpa', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["DNI","RTN"]', 1),
  ('NI', 'Nicaragua', 'Nicaragua', 'es-NI', 'es', 'NIO', '[]', 'America/Managua', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["cedula","RUC"]', 1),
  ('DO', 'Dominican Republic', 'República Dominicana', 'es-DO', 'es', 'DOP', '[]', 'America/Santo_Domingo', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["cedula","RNC"]', 1),
  ('CU', 'Cuba', 'Cuba', 'es-CU', 'es', 'CUP', '[]', 'America/Havana', 1, 'dd/MM/yyyy', 'd MMMM yyyy', '["carne_identidad"]', 1),
  ('PR', 'Puerto Rico', 'Puerto Rico', 'es-PR', 'es', 'USD', '[]', 'America/Puerto_Rico', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["SSN"]', 1),
  ('BR', 'Brazil', 'Brasil', 'pt-BR', 'pt', 'BRL', '[]', 'America/Sao_Paulo', 0, 'dd/MM/yyyy', 'd MMMM yyyy', '["CPF","CNPJ"]', 0);
