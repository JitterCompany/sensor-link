-- Fan output on the SL23 connector of the demo board (`IO_16`).
ALTER TABLE device_settings
    ADD COLUMN fan TEXT NOT NULL DEFAULT 'off'
        CHECK (fan IN ('off', 'on'));

COMMENT ON COLUMN device_settings.fan IS 'Fan output on the SL23 connector: off or on';
