/**
 * Matches a recorded allergy against a medicine for the register's safety alert.
 *
 * People report "penicilina", "sulfas" or "aspirina", not the active ingredient
 * on the box, so names alone stay silent in the most common cases. The tables
 * are short on purpose: they cover frequent Colombian retail medicines, not every
 * cross-reaction. A pharmacist must review any change to them.
 *
 * @module application/pharmacy/allergy-match
 */

/** `ingredient`: same substance. `family`: same or related class, ask the pharmacist. */
export type AllergyMatch = 'ingredient' | 'family';

/** Words that name a salt, a hydrate or an acid, never the substance by themselves. */
const MODIFIERS = new Set([
  'sodico',
  'sodica',
  'potasico',
  'potasica',
  'calcico',
  'calcica',
  'magnesico',
  'magnesica',
  'trihidrato',
  'dihidrato',
  'monohidrato',
  'hemihidrato',
  'anhidro',
  'anhidra',
  'clorhidrato',
  'hidrocloruro',
  'hcl',
  'bromhidrato',
  'maleato',
  'tartrato',
  'succinato',
  'besilato',
  'mesilato',
  'fosfato',
  'acetato',
  'citrato',
  'fumarato',
  'valerato',
  'propionato',
  'dipropionato',
  'acido',
  'de',
  'del',
]);

/** Other names of the same substance, mapped to the one used on Colombian labels. */
const SYNONYMS: ReadonlyMap<string, string> = new Map([
  ['paracetamol', 'acetaminofen'],
  ['metamizol', 'dipirona'],
  ['aspirina', 'acetilsalicilico'],
  ['cotrimoxazol', 'sulfametoxazol'],
]);

interface AllergyFamily {
  /** How a person names the whole family. */
  names: readonly string[];
  members: readonly string[];
}

const FAMILIES: readonly AllergyFamily[] = [
  {
    // One family: INVIMA advises against amoxicillin after a severe reaction to a cephalosporin.
    names: [
      'betalactamico',
      'betalactamicos',
      'penicilina',
      'penicilinas',
      'cefalosporina',
      'cefalosporinas',
    ],
    members: [
      'amoxicilina',
      'ampicilina',
      'bencilpenicilina',
      'cloxacilina',
      'dicloxacilina',
      'fenoximetilpenicilina',
      'flucloxacilina',
      'oxacilina',
      'piperacilina',
      'sultamicilina',
      'cefaclor',
      'cefadroxilo',
      'cefalexina',
      'cefalotina',
      'cefazolina',
      'cefdinir',
      'cefditoren',
      'cefepima',
      'cefepime',
      'cefixima',
      'cefotaxima',
      'cefpodoxima',
      'cefprozilo',
      'cefradina',
      'ceftazidima',
      'ceftibuteno',
      'ceftriaxona',
      'cefuroxima',
    ],
  },
  {
    names: ['sulfa', 'sulfas', 'sulfamida', 'sulfamidas', 'sulfonamida', 'sulfonamidas'],
    members: [
      'sulfacetamida',
      'sulfadiazina',
      'sulfadoxina',
      'sulfametoxazol',
      'sulfasalazina',
      'sulfisoxazol',
    ],
  },
  {
    names: ['aine', 'aines', 'antiinflamatorio', 'antiinflamatorios'],
    members: [
      'aceclofenaco',
      'acetilsalicilico',
      'celecoxib',
      'clonixinato',
      'dexibuprofeno',
      'dexketoprofeno',
      'diclofenaco',
      'dipirona',
      'etodolaco',
      'etoricoxib',
      'flurbiprofeno',
      'ibuprofeno',
      'indometacina',
      'ketoprofeno',
      'ketorolaco',
      'lornoxicam',
      'mefenamico',
      'meloxicam',
      'naproxeno',
      'nimesulida',
      'piroxicam',
      'sulindaco',
      'tenoxicam',
    ],
  },
];

const FAMILIES_BY_WORD: ReadonlyMap<string, AllergyFamily> = new Map(
  FAMILIES.flatMap(family =>
    [...family.names, ...family.members].map((word): [string, AllergyFamily] => [word, family])
  )
);

function fold(value: string): string {
  return value.normalize('NFKD').replace(/\p{M}/gu, '').toLocaleLowerCase('en-US');
}

function substanceWords(value: string): string[] {
  const words = fold(value)
    .split(/[^a-z0-9]+/)
    .filter(word => word.length >= 3);
  const base = words.filter(word => !MODIFIERS.has(word));
  return (base.length > 0 ? base : words).map(word => SYNONYMS.get(word) ?? word);
}

/** "Amoxicilina + Ácido clavulánico" is an allergy to either of its components. */
function components(value: string): string[] {
  return value.split(/[+/,;]|\s(?:y|con)\s/i).filter(part => part.trim() !== '');
}

/**
 * Compare whole words, so "Sulfa" never matches "Sulfato ferroso". Returns the
 * strongest match, or null when the names and the family table say nothing.
 */
export function matchAllergy(
  medicineIngredient: string | null | undefined,
  allergyIngredient: string
): AllergyMatch | null {
  if (!medicineIngredient) return null;
  const compact = (value: string) => fold(value).replace(/\s+/g, '');
  if (compact(medicineIngredient) === compact(allergyIngredient)) return 'ingredient';

  const medicineWords = substanceWords(medicineIngredient);
  const sameSubstance = components(allergyIngredient).some(component => {
    const words = substanceWords(component);
    if (words.length === 0) return false;
    if (words.join(' ') === medicineWords.join(' ')) return true;
    return words.every(word => word.length >= 4 && medicineWords.includes(word));
  });
  if (sameSubstance) return 'ingredient';

  const medicineFamilies = new Set(medicineWords.map(word => FAMILIES_BY_WORD.get(word)));
  const sameFamily = substanceWords(allergyIngredient).some(word => {
    const family = FAMILIES_BY_WORD.get(word);
    return family !== undefined && medicineFamilies.has(family);
  });
  return sameFamily ? 'family' : null;
}
