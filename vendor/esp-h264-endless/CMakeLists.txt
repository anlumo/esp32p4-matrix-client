idf_component_register(SRCS "encoder.c" INCLUDE_DIRS "."
                       REQUIRES espressif__esp_h264
                       PRIV_REQUIRES esp_hw_support efuse esp_mm)

# It is a changed file of that component and needs what is private there.
idf_component_get_property(original espressif__esp_h264 COMPONENT_DIR)
target_include_directories(${COMPONENT_LIB} PRIVATE
    "${original}/port/inc" "${original}/hw/src" "${original}/hw/hal/esp32p4"
    "${original}/hw/soc/esp32p4" "${original}/hw/soc/esp32p4/hw_ver3")
