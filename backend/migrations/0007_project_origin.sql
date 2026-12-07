-- The file a project was imported from, as the importing client named it (an MCP client's path on
-- its own machine). nib never reads it, and couldn't: the file is on the client's disk. It lets the
-- importer find the project again instead of importing a duplicate, and says where the touched-up
-- drawing goes back to.
alter table projects add column origin text;
