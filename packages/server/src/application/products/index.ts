/** Product catalog mutation use-case boundary. */
export { createProduct, createProductForImport, type ProductImportCache } from './createProduct.js';
export { createProductVariantMatrix } from './createVariantMatrix.js';
export { getVatRateProductUsage, retaxProductsInTransaction } from './retaxProducts.js';
export { updateProduct } from './updateProduct.js';
export type { ProductMutationContext } from './types.js';
