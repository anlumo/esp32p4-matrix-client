/*
 * SPDX-License-Identifier: Apache-2.0
 *
 * The encoder of esp_h264 (hw/src/esp_h264_enc_single_hw.c of version 1.5.2) without key
 * frames at regular intervals, which the original makes after 255 pictures at the latest.
 * The hardware can do that ("gop_num = 0: infinite"), only the software around it cannot.
 * There is a key frame at the start, after an error and after esp_h264_enc_force_idr.
 */
#pragma once

#include "esp_h264_enc_single.h"
#include "esp_h264_enc_param_hw.h"

/** Like esp_h264_enc_hw_new; `gop` does not count */
esp_h264_err_t h264_endless_new(const esp_h264_enc_cfg_t *cfg, esp_h264_enc_handle_t *out_enc);

/** Like esp_h264_enc_hw_get_param_hd */
esp_h264_err_t h264_endless_settings(esp_h264_enc_handle_t enc, esp_h264_enc_param_hw_handle_t *out_param);
