-- Channels of the optional SEN6x air quality sensor on the SL23 connector.
-- NULL on a device without the sensor, and for what its variant does not
-- measure. Nullable without a default, so adding them works on the
-- compressed hypertable.
ALTER TABLE measurement_data
    ADD COLUMN pm1                 REAL,
    ADD COLUMN pm2_5               REAL,
    ADD COLUMN pm4                 REAL,
    ADD COLUMN pm10                REAL,
    ADD COLUMN humidity            REAL,
    ADD COLUMN ambient_temperature REAL,
    ADD COLUMN voc_index           REAL,
    ADD COLUMN nox_index           REAL,
    ADD COLUMN co2                 REAL,
    ADD COLUMN hcho                REAL;

COMMENT ON COLUMN measurement_data.pm1 IS 'Mass concentration PM1.0, µg/m³; NULL without a measurement';
COMMENT ON COLUMN measurement_data.pm2_5 IS 'Mass concentration PM2.5, µg/m³; NULL without a measurement';
COMMENT ON COLUMN measurement_data.pm4 IS 'Mass concentration PM4.0, µg/m³; NULL without a measurement';
COMMENT ON COLUMN measurement_data.pm10 IS 'Mass concentration PM10, µg/m³; NULL without a measurement';
COMMENT ON COLUMN measurement_data.humidity IS 'Ambient relative humidity, %; NULL without a measurement';
COMMENT ON COLUMN measurement_data.ambient_temperature IS 'Ambient temperature at the air quality sensor, degrees Celsius; NULL without a measurement';
COMMENT ON COLUMN measurement_data.voc_index IS 'VOC index, 1 to 500; NULL without a measurement';
COMMENT ON COLUMN measurement_data.nox_index IS 'NOx index, 1 to 500; NULL without a measurement';
COMMENT ON COLUMN measurement_data.co2 IS 'CO2, ppm; NULL without a measurement';
COMMENT ON COLUMN measurement_data.hcho IS 'Formaldehyde, ppb; NULL without a measurement';
