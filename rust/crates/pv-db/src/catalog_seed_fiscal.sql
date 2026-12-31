-- The rows packages/server/src/db/catalog-seed.ts writes. rust-catalog-seed.test.ts keeps both equal.
INSERT OR IGNORE INTO fiscal_identification_types (
  country_code, code, abbr, name_es, name_en, natural_person
) VALUES
  ('CO', '11', 'RC', 'Registro civil', 'Civil registry', 1),
  ('CO', '12', 'TI', 'Tarjeta de identidad', 'Identity card', 1),
  ('CO', '13', 'CC', 'Cédula de ciudadanía', 'Citizenship ID', 1),
  ('CO', '21', 'TE', 'Tarjeta de extranjería', 'Foreigner card', 1),
  ('CO', '22', 'CE', 'Cédula de extranjería', 'Foreigner ID', 1),
  ('CO', '31', 'NIT', 'Número de identificación tributaria', 'Tax identification number', 0),
  ('CO', '41', 'PA', 'Pasaporte', 'Passport', 1),
  ('CO', '42', 'TDE', 'Tipo de documento extranjero', 'Foreign document type', 1),
  ('CO', '47', 'PEP', 'Permiso especial de permanencia', 'Special stay permit', 1),
  ('CO', '91', 'NUIP', 'Número único de identificación personal', 'Unique personal identification number', 1),
  ('MX', 'RFC', 'RFC', 'Registro Federal de Contribuyentes', 'Federal taxpayer registry', 0),
  ('MX', 'CURP', 'CURP', 'Clave Única de Registro de Población', 'Unique population registry code', 1),
  ('MX', 'IFE', 'IFE', 'Credencial para Votar', 'Voter credential', 1),
  ('MX', 'PA', 'PA', 'Pasaporte', 'Passport', 1),
  ('PE', '0', 'NDOM', 'No domiciliado, sin RUC', 'Non-domiciled, no RUC', 0),
  ('PE', '1', 'DNI', 'Documento Nacional de Identidad', 'National identity document', 1),
  ('PE', '4', 'CE', 'Carné de Extranjería', 'Foreigner card', 1),
  ('PE', '6', 'RUC', 'Registro Único de Contribuyentes', 'Unique taxpayer registry', 0),
  ('PE', '7', 'PA', 'Pasaporte', 'Passport', 1),
  ('CL', 'RUT', 'RUT', 'Rol Único Tributario', 'Unique tax registry', 0),
  ('CL', 'RUN', 'RUN', 'Rol Único Nacional', 'Unique national registry', 1),
  ('CL', 'EXT', 'EXT', 'Extranjero', 'Foreigner', 1),
  ('CL', 'PA', 'PA', 'Pasaporte', 'Passport', 1);
