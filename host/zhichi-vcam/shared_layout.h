#pragma once
#include <windows.h>
#include <stdint.h>
#include <stddef.h>

#define ZHICHI_VCAM_NAME L"Global\\ZhichiVCamFrameV1"
#define ZHICHI_VCAM_MAGIC 0x5A435643u
#define ZHICHI_VCAM_VERSION 1u
#define ZHICHI_VCAM_WIDTH 1280u
#define ZHICHI_VCAM_HEIGHT 720u
#define ZHICHI_VCAM_NV12_BYTES (ZHICHI_VCAM_WIDTH * ZHICHI_VCAM_HEIGHT * 3u / 2u)
#define ZHICHI_VCAM_HEADER_BYTES 64u

struct ZhichiVCamSharedHeader {
    uint32_t magic, version, width, height;
    volatile LONG active, active_slot;
    volatile LONG64 frame_seq, pts_us;
    uint8_t reserved[24];
};
static_assert(sizeof(ZhichiVCamSharedHeader) == ZHICHI_VCAM_HEADER_BYTES);
static_assert(offsetof(ZhichiVCamSharedHeader, frame_seq) == 24);
