#pragma once

#include <ntddk.h>
#include <portcls.h>
#include <ks.h>
#include <ksmedia.h>
#include <stdunk.h>

#include "ring_loopback.h"

#define VOXCLIX_POOL_TAG 'CVXV'

// Supported virtual cable sample rates and formats (stereo 48 kHz primary).
constexpr ULONG kDefaultSampleRate = 48000;
constexpr ULONG kMinSampleRate = 44100;
constexpr ULONG kMaxSampleRate = 48000;
constexpr ULONG kChannelCount = 2;
constexpr ULONG kBitsPerSample32 = 32;
constexpr ULONG kBitsPerSample16 = 16;

// Periodic WaveRT software DMA pump interval (5 ms = 240 stereo frames @ 48 kHz).
constexpr LONG kDpcPeriodMs = 5;

enum class VoxClixStreamDirection {
    Render,
    Capture,
};

struct VoxClixSharedAdapterContext {
    voxclix::driver::VoxClixLoopbackRing loopback_ring;
    LONG active_render_streams;
    LONG active_capture_streams;
};

class CVoxClixWaveRTStream;

class CVoxClixWaveRTMiniport final
    : public IMiniportWaveRT,
      public CUnknown {
public:
    DECLARE_STD_UNKNOWN();

    CVoxClixWaveRTMiniport(
        PUNKNOWN outer,
        VoxClixStreamDirection direction,
        VoxClixSharedAdapterContext* shared_ctx
    );
    ~CVoxClixWaveRTMiniport() override;

    STDMETHODIMP Init(
        _In_ PUNKNOWN unknown_adapter,
        _In_ PRESOURCELIST resource_list,
        _In_ PPORTWAVERT port
    ) override;

    STDMETHODIMP GetDescription(_Out_ PPCFILTER_DESCRIPTOR* description) override;

    STDMETHODIMP DataRangeIntersection(
        _In_ ULONG pin_id,
        _In_ PKSDATARANGE client_data_range,
        _In_ PKSDATARANGE my_data_range,
        _In_ ULONG output_buffer_length,
        _Out_writes_bytes_to_opt_(output_buffer_length, *resultant_format_length) PVOID resultant_format,
        _Out_ PULONG resultant_format_length
    ) override;

    STDMETHODIMP GetDeviceDescription(_Out_ PDEVICE_DESCRIPTION device_description) override;

    STDMETHODIMP NewStream(
        _Out_ PMINIPORTWAVERTSTREAM* out_stream,
        _In_ PPORTWAVERTSTREAM port_stream,
        _In_ ULONG pin,
        _In_ BOOLEAN capture,
        _In_ PKSDATAFORMAT data_format
    ) override;

    VoxClixSharedAdapterContext* SharedContext() const { return shared_ctx_; }
    VoxClixStreamDirection Direction() const { return direction_; }

private:
    VoxClixStreamDirection direction_;
    VoxClixSharedAdapterContext* shared_ctx_;
    PPORTWAVERT port_;
};

class CVoxClixWaveRTStream final
    : public IMiniportWaveRTStream,
      public CUnknown {
public:
    DECLARE_STD_UNKNOWN();

    CVoxClixWaveRTStream(
        PUNKNOWN outer,
        CVoxClixWaveRTMiniport* miniport,
        PPORTWAVERTSTREAM port_stream,
        VoxClixStreamDirection direction
    );
    ~CVoxClixWaveRTStream() override;

    NTSTATUS Init(_In_ PKSDATAFORMAT data_format);

    STDMETHODIMP AllocateAudioBuffer(
        _In_ ULONG requested_size,
        _Out_ PMDL* audio_buffer_mdl,
        _Out_ ULONG* actual_size,
        _Out_ ULONG* offset_from_first_page,
        _Out_ MEMORY_CACHING_TYPE* cache_type
    ) override;

    STDMETHODIMP_(VOID) FreeAudioBuffer(
        _In_opt_ PMDL audio_buffer_mdl,
        _In_ ULONG buffer_size
    ) override;

    STDMETHODIMP_(VOID) GetHWLatency(_Out_ KSRTAUDIO_HWLATENCY* hw_latency) override;

    STDMETHODIMP GetPositionRegister(_Out_ KSRTAUDIO_HWREGISTER* register_info) override;
    STDMETHODIMP GetClockRegister(_Out_ KSRTAUDIO_HWREGISTER* register_info) override;

    STDMETHODIMP GetPosition(_Out_ PKSAUDIO_POSITION position) override;
    STDMETHODIMP SetFormat(_In_ PKSDATAFORMAT format) override;
    STDMETHODIMP SetState(_In_ KSSTATE state) override;

private:
    static KDEFERRED_ROUTINE DpcRoutine;
    void PumpAudioBlock();

    CVoxClixWaveRTMiniport* miniport_;
    PPORTWAVERTSTREAM port_stream_;
    VoxClixStreamDirection direction_;
    KSSTATE state_;

    ULONG sample_rate_;
    ULONG bits_per_sample_;
    ULONG block_align_;

    PUCHAR dma_buffer_;
    PMDL dma_mdl_;
    ULONG dma_buffer_bytes_;
    ULONGLONG byte_position_;
    ULONG dma_cursor_;

    KTIMER dpc_timer_;
    KDPC dpc_;
    KSPIN_LOCK lock_;
};

extern "C" {
DRIVER_INITIALIZE DriverEntry;
DRIVER_ADD_DEVICE VoxClixAddDevice;
NTSTATUS VoxClixStartDevice(
    _In_ PDEVICE_OBJECT device_object,
    _In_ PIRP irp,
    _In_ PRESOURCELIST resource_list
);
}
