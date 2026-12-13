import { describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import { classifyFatalCause } from '../server-host/fatal-cause.ts';

describe('classifyFatalCause pre-migration & downgrade causes (#674)', () => {
  it('classifies SCHEMA_NEWER_THAN_APP as schema-downgrade across worker serialization', () => {
    const withCode = Object.assign(new Error('Database schema is newer'), {
      code: 'SCHEMA_NEWER_THAN_APP',
    });
    assert.equal(classifyFatalCause(withCode), 'schema-downgrade');

    const byName = new Error('Schema downgrade detected');
    byName.name = 'SchemaNewerThanAppError';
    assert.equal(classifyFatalCause(byName), 'schema-downgrade');
  });

  it('classifies PRE_MIGRATION_BACKUP_FAILED as pre-migration-backup', () => {
    const withCode = Object.assign(new Error('Insufficient disk space'), {
      code: 'PRE_MIGRATION_BACKUP_FAILED',
    });
    assert.equal(classifyFatalCause(withCode), 'pre-migration-backup');

    const byName = new Error('Backup failed');
    byName.name = 'PreMigrationBackupError';
    assert.equal(classifyFatalCause(byName), 'pre-migration-backup');
  });
});
