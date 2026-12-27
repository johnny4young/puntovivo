import { API, ModuleKind, ScriptKind, ScriptTarget } from 'typescript/sync';
import { SyntaxKind } from 'typescript/ast';
import {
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

export {
  ModuleKind,
  ScriptKind,
  ScriptTarget,
  SyntaxKind,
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
};

export function isStringLiteralLike(node) {
  return isStringLiteral(node) || isNoSubstitutionTemplateLiteral(node);
}

export function getModifiers(node) {
  return canHaveModifiers(node) ? node.modifiers : undefined;
}

/**
 * Open a single native TypeScript 7 worker for a batch of AST parses and
 * dispose every retained source file plus the worker on exit.
 */
export function withTsApi(fn, createApi = () => new API()) {
  const api = createApi();
  const retained = [];
  const session = {
    parseFile(fileName, sourceText, scriptKind = ScriptKind.TS) {
      const handle = api.createSourceFile(fileName, sourceText, {
        scriptTarget: ScriptTarget.ESNext,
        scriptKind,
      });
      retained.push(handle);
      return handle.sourceFile;
    },
  };
  let primaryFailed = false;
  try {
    return fn(session);
  } catch (error) {
    primaryFailed = true;
    throw error;
  } finally {
    let firstCleanupError;
    for (const handle of retained) {
      try {
        handle.dispose();
      } catch (error) {
        if (firstCleanupError === undefined) {
          firstCleanupError = error;
        }
      }
    }
    try {
      api.close();
    } catch (error) {
      if (firstCleanupError === undefined) {
        firstCleanupError = error;
      }
    }
    if (!primaryFailed && firstCleanupError !== undefined) {
      throw firstCleanupError;
    }
  }
}

export function withSourceFile(fileName, sourceText, scriptKind, fn) {
  return withTsApi(session => fn(session.parseFile(fileName, sourceText, scriptKind)));
}

export function transpileToCommonJs(sourceText) {
  const api = new API();
  try {
    return api.transpileModule(sourceText, {
      compilerOptions: {
        module: ModuleKind.CommonJS,
        target: ScriptTarget.ES2022,
      },
    }).outputText;
  } finally {
    api.close();
  }
}
