-- Legacy indexed transfer review runs after each finalized TRON range.
CREATE INDEX payments_confirming_network ON payments (network, id)
    WHERE status = 'CONFIRMING';
