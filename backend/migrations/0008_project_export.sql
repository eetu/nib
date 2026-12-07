-- Documents are files now: each user's projects are written once into their folder of files at
-- boot (`export.rs`), and this marks which ones have been. The table itself stays for a release,
-- so a rollback still finds every project where it left it.
alter table projects add column exported_at text;
