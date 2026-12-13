ALTER TABLE checkout_branding ADD COLUMN auto_return INTEGER NOT NULL DEFAULT 1 CHECK (auto_return IN (0,1));
