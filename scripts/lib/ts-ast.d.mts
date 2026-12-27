import type {
  InterfaceDeclaration,
  ModifierLike,
  Node,
  NodeArray,
  NoSubstitutionTemplateLiteral,
  SourceFile,
  StringLiteral,
} from 'typescript/ast';
import type { ScriptKind } from 'typescript/sync';

export type { InterfaceDeclaration, ModifierLike, Node, SourceFile };

export { ModuleKind, ScriptKind, ScriptTarget } from 'typescript/sync';
export { SyntaxKind } from 'typescript/ast';
export {
  canHaveModifiers,
  isArrayLiteralExpression,
  isAsExpression,
  isBinaryExpression,
  isCallExpression,
  isConditionalExpression,
  isElementAccessExpression,
  isExpressionStatement,
  isFunctionDeclaration,
  isFunctionTypeNode,
  isIdentifier,
  isInterfaceDeclaration,
  isJsxOpeningElement,
  isJsxSelfClosingElement,
  isNoSubstitutionTemplateLiteral,
  isObjectLiteralExpression,
  isParenthesizedExpression,
  isPropertyAccessExpression,
  isPropertySignatureDeclaration,
  isStringLiteral,
  isTemplateExpression,
} from 'typescript/ast/is';

export interface TsAstSession {
  parseFile(fileName: string, sourceText: string, scriptKind?: ScriptKind): SourceFile;
}

export function isStringLiteralLike(
  node: Node
): node is StringLiteral | NoSubstitutionTemplateLiteral;
export function getModifiers(node: Node): NodeArray<ModifierLike> | undefined;
export function withTsApi<T>(fn: (session: TsAstSession) => T): T;
export function withSourceFile<T>(
  fileName: string,
  sourceText: string,
  scriptKind: ScriptKind,
  fn: (sourceFile: SourceFile) => T
): T;
export function transpileToCommonJs(sourceText: string): string;
