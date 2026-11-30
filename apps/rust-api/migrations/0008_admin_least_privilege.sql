-- Least-privilege admin baseline. Existing staff keep the access they had
-- before this migration by receiving an explicit "*" grant; an account with
-- no rows now has no admin-table access at all. Accounts that already have
-- explicit grants are left untouched so narrowing survives the upgrade.
INSERT INTO rust_admin_grant (user_id, table_name, can_view, can_change, can_delete)
SELECT u.id, '*', 1, 1, 1
FROM platform_users u
WHERE u.is_staff
  AND NOT EXISTS (
    SELECT 1 FROM rust_admin_grant g WHERE g.user_id = u.id
  );
