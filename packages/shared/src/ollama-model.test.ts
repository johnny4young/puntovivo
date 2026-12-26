import assert from 'node:assert/strict';
import test from 'node:test';

import {
  canonicalOllamaModelName,
  isOllamaCloudHost,
  isOllamaCloudModelName,
} from './ollama-model.ts';

test('isOllamaCloudModelName detecta etiquetas cloud en formatos de registro, digest y sufijo :local', () => {
  const cloudCases = [
    'qwen3:cloud',
    'gpt-oss:120b-cloud',
    'qwen3:cloud:local',
    'gpt-oss:120b-cloud:local',
    '  Qwen3-Coder:480B-Cloud  ',
    'ollama.com/library/kimi-k2:cloud',
    'registry.ollama.ai/library/deepseek-v3.1:671b-cloud',
    'qwen3:cloud@sha256:abcdef0123456789',
    'qwen3:120b-cloud:local@sha256:abcdef',
    'localhost:11434/qwen3:cloud',
  ];
  for (const modelId of cloudCases) {
    assert.equal(isOllamaCloudModelName(modelId), true, `debió rechazar ${modelId}`);
  }
});

test('isOllamaCloudModelName permite modelos locales y puertos de registro sin etiqueta cloud', () => {
  const localCases = [
    '',
    '   ',
    'llama3.2',
    'llama3.2:latest',
    'llama3.2:local',
    'qwen3:8b',
    'embeddinggemma',
    'cloud',
    'my-cloud',
    'nimbus-cloud:7b',
    'cloud:5000/llama3.2',
    'localhost:11434/llama3.2',
    'localhost:11434/my-cloud:8b',
    'llama3.2@sha256:abcdef0123456789',
  ];
  for (const modelId of localCases) {
    assert.equal(isOllamaCloudModelName(modelId), false, `debió permitir ${modelId}`);
  }
});

test('canonicalOllamaModelName normaliza prefijos de registro, digest, :local y etiqueta :latest', () => {
  const equivalent = [
    'llama3.2',
    'llama3.2:latest',
    'llama3.2:local',
    'Llama3.2:LOCAL',
    '  llama3.2:latest:local  ',
    'library/llama3.2',
    'registry.ollama.ai/library/llama3.2',
    'ollama.com/library/llama3.2',
    'ollama.com/library/llama3.2:local',
    'llama3.2@sha256:deadbeef',
  ];
  for (const variant of equivalent) {
    assert.equal(
      canonicalOllamaModelName(variant),
      'llama3.2:latest',
      `normalización inesperada para ${variant}`
    );
  }

  assert.equal(canonicalOllamaModelName('mi-modelo'), 'mi-modelo:latest');
  assert.equal(canonicalOllamaModelName('qwen3:8b'), 'qwen3:8b');
  assert.equal(canonicalOllamaModelName('qwen3:cloud:local'), 'qwen3:cloud');
  assert.equal(canonicalOllamaModelName('cloud:5000/llama3.2'), 'cloud:5000/llama3.2:latest');
  assert.equal(canonicalOllamaModelName('   '), '');
});

test('isOllamaCloudHost rechaza ollama.com, subdominios y FQDN con punto final', () => {
  const cloudHosts = [
    'https://ollama.com',
    'https://ollama.com/api',
    'https://api.ollama.com',
    'https://ollama.com.',
    'https://api.ollama.com.',
    'https://OLLAMA.COM..',
    'http://sub.api.ollama.com:443',
  ];
  for (const url of cloudHosts) {
    assert.equal(isOllamaCloudHost(url), true, `debió rechazar host ${url}`);
  }

  const localOrInvalidHosts = [
    'http://localhost:11434',
    'http://127.0.0.1:11434',
    'https://gpu.lan:11434',
    'https://my-ollama.com',
    'https://ollama.company.local:11434',
    'not-a-url',
    '',
  ];
  for (const url of localOrInvalidHosts) {
    assert.equal(isOllamaCloudHost(url), false, `debió permitir o delegar ${url}`);
  }
});
