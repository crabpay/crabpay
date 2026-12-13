CREATE TABLE checkout_branding (
    merchant_id TEXT PRIMARY KEY REFERENCES merchants(id),
    display_name TEXT NOT NULL,
    logo_url TEXT NOT NULL,
    brand_color TEXT NOT NULL,
    support_url TEXT NOT NULL,
    terms_url TEXT NOT NULL,
    privacy_url TEXT NOT NULL,
    reminder TEXT NOT NULL
) STRICT;
