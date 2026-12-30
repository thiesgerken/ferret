-- Every run restages the whole inventory, and losing it only makes the next run read its files
-- again, so it isn't worth WAL. Anything whose loss would delete documents has to stay logged.
alter table plugin_inventory set unlogged;
