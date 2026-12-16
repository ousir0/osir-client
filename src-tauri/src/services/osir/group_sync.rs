//! Synchronize confirmed account group changes without projecting tool settings.
//! Both halves of the local binding must commit in the same SQLite transaction.
use super::*;
use crate::provider::{AuthBindingSource, ManagedBinding};
use rusqlite::{params, OptionalExtension};

impl KeyVault<LocalCredentialBackend> {
    pub(crate) fn sync_key_group(
        &self,
        db: &crate::database::Database,
        account_id: &str,
        key_id: i64,
        next: i64,
        confirmed: &NativeKeySecret,
    ) -> Result<usize, KeyVaultError> {
        if next <= 0 || key_id <= 0 {
            return Err(KeyVaultError::InvalidFormat);
        }
        validate_id(account_id)?;
        let fail = |_| KeyVaultError::Storage;
        let mut conn = db.conn.lock().map_err(|_| KeyVaultError::Storage)?;
        let tx = conn.transaction().map_err(fail)?;
        let rows = {
            let mut statement = tx
                .prepare("SELECT app_type,id,meta FROM providers WHERE meta LIKE '%osirBinding%'")
                .map_err(fail)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(fail)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(fail)?
        };
        let mut count = 0;
        for (app, id, raw) in rows {
            let Ok(mut meta) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Ok(managed) = serde_json::from_value::<ManagedBinding>(meta["osirBinding"].clone())
            else {
                continue;
            };
            let binding = &managed.binding;
            if binding.account_origin != self.account_origin
                || binding.account_id != account_id
                || binding.key_id != key_id
                || binding.group_id == Some(next)
                || managed.source != AuthBindingSource::ManagedAccount
            {
                continue;
            }
            let expected_app = binding.tool.app_name();
            if binding.provider_id != id || app != expected_app {
                return Err(KeyVaultError::BindingMismatch);
            }
            self.validate_binding(binding)?;
            managed.reference.validate()?;
            let payload: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT payload FROM osir_model_credentials WHERE service=?1 AND account=?2",
                    params![self.service, managed.reference.id],
                    |r| r.get::<_, Option<Vec<u8>>>(0),
                )
                .optional()
                .map_err(fail)?
                .flatten();
            let Some(bytes) = payload else {
                return Err(KeyVaultError::Unavailable);
            };
            if bytes.len() > MAX_RECORD {
                return Err(KeyVaultError::InvalidFormat);
            }
            let mut record: StoredRecord =
                serde_json::from_slice(&bytes).map_err(|_| KeyVaultError::InvalidFormat)?;
            if record.version != VERSION
                || record.reference != managed.reference
                || record.binding != *binding
                || record.secret != confirmed.expose()
            {
                return Err(KeyVaultError::BindingMismatch);
            }
            record.binding.group_id = Some(next);
            meta["osirBinding"]["binding"]["group_id"] = serde_json::json!(next);
            let updated = serde_json::to_vec(&record).map_err(|_| KeyVaultError::InvalidFormat)?;
            if updated.len() > MAX_RECORD {
                return Err(KeyVaultError::InvalidFormat);
            }
            if tx.execute("UPDATE osir_model_credentials SET payload=?1 WHERE service=?2 AND account=?3 AND payload=?4",params![updated,self.service,managed.reference.id,bytes]).map_err(fail)?!=1 ||
                tx.execute("UPDATE providers SET meta=?1 WHERE app_type=?2 AND id=?3 AND meta=?4",params![meta.to_string(),app,id,raw]).map_err(fail)?!=1 {
                return Err(KeyVaultError::BindingMismatch)
            }
            self.forget(&managed.reference)?;
            count += 1;
        }
        tx.commit().map_err(fail)?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;
    use crate::provider::{Provider, ProviderMeta};

    fn fixture() -> (
        Arc<Database>,
        KeyVault<LocalCredentialBackend>,
        NativeKeySecret,
    ) {
        let db = Arc::new(Database::memory().unwrap());
        let vault = KeyVault::with_backend(
            "https://osirclaw.com",
            "com.osir.fixture",
            LocalCredentialBackend::new(db.clone()),
        )
        .unwrap();
        let secret = NativeKeySecret::new("synthetic-model-key".into()).unwrap();
        (db, vault, secret)
    }

    fn add(
        db: &Database,
        vault: &KeyVault<LocalCredentialBackend>,
        account: &str,
        key: i64,
        app: &str,
        secret: &NativeKeySecret,
    ) -> ManagedBinding {
        let id = format!("synthetic-{app}-{account}-{key}");
        let binding = KeyBinding {
            account_origin: "https://osirclaw.com".into(),
            account_id: account.into(),
            key_id: key,
            group_id: Some(3),
            tool: if app == "codex" {
                KeyTool::Codex
            } else {
                KeyTool::ClaudeCode
            },
            provider_id: id.clone(),
            gateway_origin: GATEWAY_ORIGIN.into(),
        };
        let stored = vault.store(&binding, secret).unwrap();
        let managed = ManagedBinding {
            source: AuthBindingSource::ManagedAccount,
            binding,
            reference: stored.reference,
            masked_key: stored.masked_key,
        };
        let mut p = Provider::with_id(
            id.clone(),
            "fixture".into(),
            serde_json::json!({"preserved":true}),
            None,
        );
        p.meta = Some(ProviderMeta {
            osir_binding: Some(managed.clone()),
            hide_aggregation_name: Some(true),
            ..Default::default()
        });
        db.save_provider(app, &p).unwrap();
        managed
    }

    fn check(
        db: &Database,
        vault: &KeyVault<LocalCredentialBackend>,
        row: &ManagedBinding,
        group: i64,
    ) {
        let app = if row.binding.tool == KeyTool::Codex {
            "codex"
        } else {
            "claude"
        };
        let p = db
            .get_provider_by_id(&row.binding.provider_id, app)
            .unwrap()
            .unwrap();
        let meta = p.meta.unwrap();
        let saved = meta.osir_binding.unwrap();
        let mut binding = row.binding.clone();
        binding.group_id = Some(group);
        assert!(saved.binding == binding && saved.reference == row.reference);
        assert!(vault.load(&saved.reference, &binding).unwrap().is_some());
        assert!(meta.hide_aggregation_name == Some(true) && p.settings_config["preserved"] == true);
    }

    #[test]
    fn explicit_delete_retires_only_unshared_local_grant_and_rolls_back_both_changes() {
        let (db, vault, secret) = fixture();
        let row = add(&db, &vault, "42", 7, "codex", &secret);
        let other = add(&db, &vault, "42", 7, "claude", &secret);
        let id = &row.binding.provider_id;
        let original = db.get_provider_by_id(id, "codex").unwrap().unwrap();
        let mut shared = original.clone();
        shared.id = "duplicate-import".into();
        db.save_provider("codex", &shared).unwrap();
        let remove = |commit: bool| {
            let mut conn = db.conn.lock().unwrap();
            let tx = conn.transaction().unwrap();
            let meta: String = tx
                .query_row(
                    "DELETE FROM providers WHERE app_type='codex' AND id=?1 RETURNING meta",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            retire_deleted_binding(&tx, "codex", id, &meta, Some(&vault)).unwrap();
            if commit {
                tx.commit().unwrap();
            }
        };
        remove(true);
        assert!(vault.load(&row.reference, &row.binding).unwrap().is_some());
        db.save_provider("codex", &original).unwrap();
        db.delete_provider("codex", &shared.id).unwrap();
        remove(false);
        check(&db, &vault, &row, 3);
        remove(true);
        assert!(vault.load(&row.reference, &row.binding).unwrap().is_none());
        check(&db, &vault, &other, 3);
    }

    #[test]
    fn group_sync_updates_only_exact_account_and_key_across_tools() {
        let (db, vault, secret) = fixture();
        let a = add(&db, &vault, "42", 7, "codex", &secret);
        let b = add(&db, &vault, "42", 7, "claude", &secret);
        let c = add(&db, &vault, "43", 7, "codex", &secret);
        let d = add(&db, &vault, "42", 8, "claude", &secret);
        assert_eq!(vault.sync_key_group(&db, "42", 7, 10, &secret).unwrap(), 2);
        assert_eq!(vault.sync_key_group(&db, "42", 7, 10, &secret).unwrap(), 0);
        for r in [&a, &b] {
            check(&db, &vault, r, 10);
            assert!(vault.load(&r.reference, &r.binding).is_err());
        }
        for r in [&c, &d] {
            check(&db, &vault, r, 3);
        }
    }

    #[test]
    fn group_sync_rejects_rotated_key_and_rolls_back_all_providers_on_write_failure() {
        let (db, vault, secret) = fixture();
        let a = add(&db, &vault, "42", 7, "codex", &secret);
        let b = add(&db, &vault, "42", 7, "claude", &secret);
        let rotated = NativeKeySecret::new("changed-synthetic-secret".into()).unwrap();
        assert!(vault.sync_key_group(&db, "42", 7, 10, &rotated).is_err());
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER no_metadata BEFORE UPDATE ON providers BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        assert!(vault.sync_key_group(&db, "42", 7, 10, &secret).is_err());
        for r in [&a, &b] {
            check(&db, &vault, r, 3);
        }
    }
}
