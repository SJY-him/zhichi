#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "nvEncodeAPI.h"

typedef NVENCSTATUS (NVENCAPI *PFN_NvEncodeAPIGetMaxSupportedVersion)(uint32_t *version);
typedef NVENCSTATUS (NVENCAPI *PFN_NvEncodeAPICreateInstance)(NV_ENCODE_API_FUNCTION_LIST *functionList);

typedef struct ZhichiNvenc {
    HMODULE dll;
    NV_ENCODE_API_FUNCTION_LIST fn;
    void *encoder;
    NV_ENC_REGISTERED_PTR registered_input;
    NV_ENC_OUTPUT_PTR bitstream_buf;
    NV_ENC_BUFFER_FORMAT input_fmt;
    NV_ENC_INITIALIZE_PARAMS init_params;
    NV_ENC_CONFIG encode_config;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    int is_yuv444;
    int is_hevc;
    int bitstream_locked;
} ZhichiNvenc;

static void write_err(char *buf, int cap, const char *msg, NVENCSTATUS st) {
    if (!buf || cap <= 0) return;
    if (st != NV_ENC_SUCCESS) {
        _snprintf_s(buf, (size_t)cap, _TRUNCATE, "%s (NVENCSTATUS=%d)", msg, (int)st);
    } else {
        _snprintf_s(buf, (size_t)cap, _TRUNCATE, "%s", msg);
    }
}

static NV_ENC_BUFFER_FORMAT map_input_fmt(int fmt_code) {
    switch (fmt_code) {
        case 1: return NV_ENC_BUFFER_FORMAT_AYUV;
        case 2: return NV_ENC_BUFFER_FORMAT_NV12;
        default: return NV_ENC_BUFFER_FORMAT_ARGB;
    }
}

static void apply_rate_control(NV_ENC_CONFIG *cfg, uint32_t fps, uint32_t bitrate_kbps) {
    uint32_t mean_bps = bitrate_kbps * 1000u;
    uint64_t max_bps_64 = ((uint64_t)mean_bps * 27ull) / 20ull;
    if (max_bps_64 > 150000000ull) max_bps_64 = 150000000ull;
    uint32_t max_bps = (uint32_t)max_bps_64;
    // NVENC vbvBufferSize is in BITS; ~0.25s burst buffer keeps VBR responsive without TCP spikes.
    uint32_t vbv_bits = mean_bps / 4u;
    if (vbv_bits < 1500000u) vbv_bits = 1500000u;

    cfg->gopLength = (fps * 60u > 1800u) ? (fps * 60u) : 1800u;
    cfg->frameIntervalP = 1; // zero B-frames

    cfg->rcParams.version = NV_ENC_RC_PARAMS_VER;
    cfg->rcParams.rateControlMode = NV_ENC_PARAMS_RC_VBR;
    cfg->rcParams.averageBitRate = mean_bps;
    cfg->rcParams.maxBitRate = max_bps;
    cfg->rcParams.vbvBufferSize = vbv_bits;
    cfg->rcParams.vbvInitialDelay = vbv_bits;
    cfg->rcParams.zeroReorderDelay = 1;
    cfg->rcParams.enableAQ = 1; // Spatial AQ: drastically preserves fine game/text detail
    cfg->rcParams.aqStrength = 8;
    cfg->rcParams.enableTemporalAQ = 0;
    cfg->rcParams.enableLookahead = 0;
    // Single-pass P4 + Spatial AQ cuts RTX 5080 encode time to ~3ms so cross-GPU Optimus
    // pipelines have massive headroom below the 16.67ms 60fps budget even under 3D game load.
    cfg->rcParams.multiPass = NV_ENC_MULTI_PASS_DISABLED;
}

static int load_nvenc_dll(HMODULE *out_dll, NV_ENCODE_API_FUNCTION_LIST *out_fn, char *err_buf, int err_cap) {
    HMODULE dll = LoadLibraryW(L"nvEncodeAPI64.dll");
    if (!dll) {
        write_err(err_buf, err_cap, "nvEncodeAPI64.dll not found", NV_ENC_SUCCESS);
        return 0;
    }

    PFN_NvEncodeAPIGetMaxSupportedVersion get_max_ver =
        (PFN_NvEncodeAPIGetMaxSupportedVersion)GetProcAddress(dll, "NvEncodeAPIGetMaxSupportedVersion");
    PFN_NvEncodeAPICreateInstance create_inst =
        (PFN_NvEncodeAPICreateInstance)GetProcAddress(dll, "NvEncodeAPICreateInstance");
    if (!get_max_ver || !create_inst) {
        FreeLibrary(dll);
        write_err(err_buf, err_cap, "nvEncodeAPI64.dll missing required exports", NV_ENC_SUCCESS);
        return 0;
    }

    uint32_t max_ver = 0;
    NVENCSTATUS st = get_max_ver(&max_ver);
    if (st != NV_ENC_SUCCESS) {
        FreeLibrary(dll);
        write_err(err_buf, err_cap, "NvEncodeAPIGetMaxSupportedVersion failed", st);
        return 0;
    }
    uint32_t max_major = max_ver >> 4;
    uint32_t max_minor = max_ver & 0xFu;
    if (max_major < NVENCAPI_MAJOR_VERSION ||
        (max_major == NVENCAPI_MAJOR_VERSION && max_minor < NVENCAPI_MINOR_VERSION)) {
        FreeLibrary(dll);
        if (err_buf && err_cap > 0) {
            _snprintf_s(err_buf, (size_t)err_cap, _TRUNCATE,
                        "NVENC driver API %u.%u < required %u.%u",
                        max_major, max_minor, NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION);
        }
        return 0;
    }

    memset(out_fn, 0, sizeof(*out_fn));
    out_fn->version = NV_ENCODE_API_FUNCTION_LIST_VER;
    st = create_inst(out_fn);
    if (st != NV_ENC_SUCCESS) {
        FreeLibrary(dll);
        write_err(err_buf, err_cap, "NvEncodeAPICreateInstance failed", st);
        return 0;
    }

    *out_dll = dll;
    return 1;
}

void zhichi_nvenc_destroy(ZhichiNvenc *h) {
    if (!h) return;
    if (h->encoder) {
        if (h->bitstream_locked && h->bitstream_buf && h->fn.nvEncUnlockBitstream) {
            h->fn.nvEncUnlockBitstream(h->encoder, h->bitstream_buf);
            h->bitstream_locked = 0;
        }
        if (h->registered_input && h->fn.nvEncUnregisterResource) {
            h->fn.nvEncUnregisterResource(h->encoder, h->registered_input);
            h->registered_input = NULL;
        }
        if (h->bitstream_buf && h->fn.nvEncDestroyBitstreamBuffer) {
            h->fn.nvEncDestroyBitstreamBuffer(h->encoder, h->bitstream_buf);
            h->bitstream_buf = NULL;
        }
        if (h->fn.nvEncDestroyEncoder) {
            h->fn.nvEncDestroyEncoder(h->encoder);
        }
        h->encoder = NULL;
    }
    if (h->dll) {
        FreeLibrary(h->dll);
        h->dll = NULL;
    }
    free(h);
}

ZhichiNvenc *zhichi_nvenc_create(
    void *d3d11_device,
    void *d3d11_input_texture,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int is_hevc,
    int is_yuv444,
    int input_fmt_code,
    char *err_buf,
    int err_cap
) {
    if (!d3d11_device || !d3d11_input_texture || width == 0 || height == 0) {
        write_err(err_buf, err_cap, "invalid arguments", NV_ENC_SUCCESS);
        return NULL;
    }

    ZhichiNvenc *h = (ZhichiNvenc *)calloc(1, sizeof(ZhichiNvenc));
    if (!h) {
        write_err(err_buf, err_cap, "out of memory", NV_ENC_SUCCESS);
        return NULL;
    }

    if (!load_nvenc_dll(&h->dll, &h->fn, err_buf, err_cap)) {
        free(h);
        return NULL;
    }

    NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS sess_params;
    memset(&sess_params, 0, sizeof(sess_params));
    sess_params.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
    sess_params.deviceType = NV_ENC_DEVICE_TYPE_DIRECTX;
    sess_params.device = d3d11_device;
    sess_params.apiVersion = NVENCAPI_VERSION;

    NVENCSTATUS st = h->fn.nvEncOpenEncodeSessionEx(&sess_params, &h->encoder);
    if (st != NV_ENC_SUCCESS) {
        write_err(err_buf, err_cap, "nvEncOpenEncodeSessionEx failed", st);
        zhichi_nvenc_destroy(h);
        return NULL;
    }

    GUID codec_guid = is_hevc ? NV_ENC_CODEC_HEVC_GUID : NV_ENC_CODEC_H264_GUID;

    if (is_yuv444) {
        NV_ENC_CAPS_PARAM caps_param;
        memset(&caps_param, 0, sizeof(caps_param));
        caps_param.version = NV_ENC_CAPS_PARAM_VER;
        caps_param.capsToQuery = NV_ENC_CAPS_SUPPORT_YUV444_ENCODE;
        int caps_val = 0;
        st = h->fn.nvEncGetEncodeCaps(h->encoder, codec_guid, &caps_param, &caps_val);
        if (st != NV_ENC_SUCCESS || caps_val <= 0) {
            write_err(err_buf, err_cap, "GPU does not support YUV 4:4:4 encode", st);
            zhichi_nvenc_destroy(h);
            return NULL;
        }
    }

    GUID preset_guid = (fps > 60) ? NV_ENC_PRESET_P3_GUID : NV_ENC_PRESET_P4_GUID;
    NV_ENC_TUNING_INFO tuning = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;

    NV_ENC_PRESET_CONFIG preset_cfg;
    memset(&preset_cfg, 0, sizeof(preset_cfg));
    preset_cfg.version = NV_ENC_PRESET_CONFIG_VER;
    preset_cfg.presetCfg.version = NV_ENC_CONFIG_VER;

    st = h->fn.nvEncGetEncodePresetConfigEx(h->encoder, codec_guid, preset_guid, tuning, &preset_cfg);
    if (st != NV_ENC_SUCCESS) {
        write_err(err_buf, err_cap, "nvEncGetEncodePresetConfigEx failed", st);
        zhichi_nvenc_destroy(h);
        return NULL;
    }

    h->encode_config = preset_cfg.presetCfg;
    h->encode_config.version = NV_ENC_CONFIG_VER;
    apply_rate_control(&h->encode_config, fps, bitrate_kbps);

    if (is_hevc) {
        NV_ENC_CONFIG_HEVC *hevc = &h->encode_config.encodeCodecConfig.hevcConfig;
        h->encode_config.profileGUID =
            is_yuv444 ? NV_ENC_HEVC_PROFILE_FREXT_GUID : NV_ENC_HEVC_PROFILE_MAIN_GUID;
        hevc->chromaFormatIDC = is_yuv444 ? 3u : 1u;
        hevc->pixelBitDepthMinus8 = 0u;
        hevc->idrPeriod = h->encode_config.gopLength;
        hevc->repeatSPSPPS = 1u;
        hevc->disableSPSPPS = 0u;
        hevc->outputAUD = 0u;
        hevc->sliceMode = 0u;
        hevc->sliceModeData = 0u;

        hevc->hevcVUIParameters.videoSignalTypePresentFlag = 1u;
        hevc->hevcVUIParameters.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        hevc->hevcVUIParameters.videoFullRangeFlag = 1u;
        hevc->hevcVUIParameters.colourDescriptionPresentFlag = 1u;
        hevc->hevcVUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
        hevc->hevcVUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
        hevc->hevcVUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
        hevc->hevcVUIParameters.timingInfoPresentFlag = 1u;
        hevc->hevcVUIParameters.numUnitInTicks = 1u;
        hevc->hevcVUIParameters.timeScale = fps;
    } else {
        NV_ENC_CONFIG_H264 *h264 = &h->encode_config.encodeCodecConfig.h264Config;
        h->encode_config.profileGUID =
            is_yuv444 ? NV_ENC_H264_PROFILE_HIGH_444_GUID : NV_ENC_H264_PROFILE_HIGH_GUID;
        h264->chromaFormatIDC = is_yuv444 ? 3u : 1u;
        h264->idrPeriod = h->encode_config.gopLength;
        h264->repeatSPSPPS = 1u;
        h264->disableSPSPPS = 0u;
        h264->outputAUD = 0u;
        h264->entropyCodingMode = NV_ENC_H264_ENTROPY_CODING_MODE_CABAC;
        h264->h264VUIParameters.videoSignalTypePresentFlag = 1u;
        h264->h264VUIParameters.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        h264->h264VUIParameters.videoFullRangeFlag = 1u;
        h264->h264VUIParameters.colourDescriptionPresentFlag = 1u;
        h264->h264VUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
        h264->h264VUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
        h264->h264VUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
    }

    memset(&h->init_params, 0, sizeof(h->init_params));
    h->init_params.version = NV_ENC_INITIALIZE_PARAMS_VER;
    h->init_params.encodeGUID = codec_guid;
    h->init_params.presetGUID = preset_guid;
    h->init_params.encodeWidth = width;
    h->init_params.encodeHeight = height;
    h->init_params.darWidth = width;
    h->init_params.darHeight = height;
    h->init_params.frameRateNum = fps;
    h->init_params.frameRateDen = 1;
    h->init_params.enableEncodeAsync = 0; // Synchronous mode: ~2ms on RTX, zero event-queue complexity
    h->init_params.enablePTD = 1;
    h->init_params.encodeConfig = &h->encode_config;
    h->init_params.maxEncodeWidth = width;
    h->init_params.maxEncodeHeight = height;
    h->init_params.tuningInfo = tuning;

    st = h->fn.nvEncInitializeEncoder(h->encoder, &h->init_params);
    if (st != NV_ENC_SUCCESS) {
        // Fallback: retry without two-pass if a specific driver/profile rejects multiPass
        h->encode_config.rcParams.multiPass = NV_ENC_MULTI_PASS_DISABLED;
        st = h->fn.nvEncInitializeEncoder(h->encoder, &h->init_params);
        if (st != NV_ENC_SUCCESS) {
            write_err(err_buf, err_cap, "nvEncInitializeEncoder failed", st);
            zhichi_nvenc_destroy(h);
            return NULL;
        }
    }

    h->input_fmt = map_input_fmt(input_fmt_code);
    NV_ENC_REGISTER_RESOURCE reg;
    memset(&reg, 0, sizeof(reg));
    reg.version = NV_ENC_REGISTER_RESOURCE_VER;
    reg.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
    reg.width = width;
    reg.height = height;
    reg.pitch = 0;
    reg.subResourceIndex = 0;
    reg.resourceToRegister = d3d11_input_texture;
    reg.bufferFormat = h->input_fmt;
    reg.bufferUsage = NV_ENC_INPUT_IMAGE;

    st = h->fn.nvEncRegisterResource(h->encoder, &reg);
    if (st != NV_ENC_SUCCESS) {
        write_err(err_buf, err_cap, "nvEncRegisterResource(D3D11) failed", st);
        zhichi_nvenc_destroy(h);
        return NULL;
    }
    h->registered_input = reg.registeredResource;

    NV_ENC_CREATE_BITSTREAM_BUFFER bs;
    memset(&bs, 0, sizeof(bs));
    bs.version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
    st = h->fn.nvEncCreateBitstreamBuffer(h->encoder, &bs);
    if (st != NV_ENC_SUCCESS) {
        write_err(err_buf, err_cap, "nvEncCreateBitstreamBuffer failed", st);
        zhichi_nvenc_destroy(h);
        return NULL;
    }
    h->bitstream_buf = bs.bitstreamBuffer;
    h->width = width;
    h->height = height;
    h->fps = fps;
    h->is_yuv444 = is_yuv444;
    h->is_hevc = is_hevc;
    return h;
}

int zhichi_nvenc_reconfigure(ZhichiNvenc *h, uint32_t fps, uint32_t bitrate_kbps) {
    if (!h || !h->encoder) return 0;
    apply_rate_control(&h->encode_config, fps, bitrate_kbps);
    if (h->is_hevc) {
        h->encode_config.encodeCodecConfig.hevcConfig.idrPeriod = h->encode_config.gopLength;
        h->encode_config.encodeCodecConfig.hevcConfig.hevcVUIParameters.timeScale = fps;
    } else {
        h->encode_config.encodeCodecConfig.h264Config.idrPeriod = h->encode_config.gopLength;
    }
    h->init_params.frameRateNum = fps;
    h->init_params.frameRateDen = 1;
    h->init_params.encodeConfig = &h->encode_config;

    NV_ENC_RECONFIGURE_PARAMS rec;
    memset(&rec, 0, sizeof(rec));
    rec.version = NV_ENC_RECONFIGURE_PARAMS_VER;
    rec.reInitEncodeParams = h->init_params;
    rec.resetEncoder = 0;
    rec.forceIDR = 1;

    NVENCSTATUS st = h->fn.nvEncReconfigureEncoder(h->encoder, &rec);
    if (st == NV_ENC_SUCCESS) {
        h->fps = fps;
        return 1;
    }
    return 0;
}

int zhichi_nvenc_encode(
    ZhichiNvenc *h,
    uint64_t pts_100ns,
    uint64_t duration_100ns,
    int force_idr,
    const uint8_t **out_ptr,
    uint32_t *out_len,
    int *out_is_kf,
    uint32_t *out_avg_qp,
    char *err_buf,
    int err_cap
) {
    if (!h || !h->encoder || !out_ptr || !out_len || !out_is_kf) {
        write_err(err_buf, err_cap, "invalid encode arguments", NV_ENC_SUCCESS);
        return 0;
    }

    NV_ENC_MAP_INPUT_RESOURCE map_res;
    memset(&map_res, 0, sizeof(map_res));
    map_res.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
    map_res.registeredResource = h->registered_input;

    NVENCSTATUS st = h->fn.nvEncMapInputResource(h->encoder, &map_res);
    if (st != NV_ENC_SUCCESS) {
        write_err(err_buf, err_cap, "nvEncMapInputResource failed", st);
        return 0;
    }

    NV_ENC_PIC_PARAMS pic;
    memset(&pic, 0, sizeof(pic));
    pic.version = NV_ENC_PIC_PARAMS_VER;
    pic.inputWidth = h->width;
    pic.inputHeight = h->height;
    pic.inputPitch = h->width;
    pic.inputBuffer = map_res.mappedResource;
    pic.outputBitstream = h->bitstream_buf;
    pic.bufferFmt = map_res.mappedBufferFmt;
    pic.pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
    pic.inputTimeStamp = pts_100ns;
    pic.inputDuration = duration_100ns;
    if (force_idr) {
        pic.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
    }

    st = h->fn.nvEncEncodePicture(h->encoder, &pic);
    h->fn.nvEncUnmapInputResource(h->encoder, map_res.mappedResource);
    if (st != NV_ENC_SUCCESS) {
        write_err(err_buf, err_cap, "nvEncEncodePicture failed", st);
        return 0;
    }

    NV_ENC_LOCK_BITSTREAM lock_bs;
    memset(&lock_bs, 0, sizeof(lock_bs));
    lock_bs.version = NV_ENC_LOCK_BITSTREAM_VER;
    lock_bs.outputBitstream = h->bitstream_buf;

    st = h->fn.nvEncLockBitstream(h->encoder, &lock_bs);
    if (st != NV_ENC_SUCCESS) {
        write_err(err_buf, err_cap, "nvEncLockBitstream failed", st);
        return 0;
    }
    h->bitstream_locked = 1;

    *out_ptr = (const uint8_t *)lock_bs.bitstreamBufferPtr;
    *out_len = lock_bs.bitstreamSizeInBytes;
    *out_is_kf = (lock_bs.pictureType == NV_ENC_PIC_TYPE_IDR || lock_bs.pictureType == NV_ENC_PIC_TYPE_I) ? 1 : 0;
    if (out_avg_qp) {
        *out_avg_qp = lock_bs.frameAvgQP;
    }
    return 1;
}

void zhichi_nvenc_unlock(ZhichiNvenc *h) {
    if (!h || !h->encoder || !h->bitstream_locked) return;
    h->fn.nvEncUnlockBitstream(h->encoder, h->bitstream_buf);
    h->bitstream_locked = 0;
}
