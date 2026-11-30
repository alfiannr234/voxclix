#include "voxclix_vac.h"

namespace {

VoxClixSharedAdapterContext* g_shared_adapter_ctx = nullptr;

// PCM 16-bit and IEEE float 32-bit stereo 44.1 kHz - 48 kHz WaveRT pin formats.
KSDATARANGE_AUDIO g_pin_data_ranges[] = {
    {
        {
            sizeof(KSDATARANGE_AUDIO),
            0,
            0,
            0,
            STATICGUIDOF(KSDATAFORMAT_TYPE_AUDIO),
            STATICGUIDOF(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT),
            STATICGUIDOF(KSDATAFORMAT_SPECIFIER_WAVEFORMATEX)
        },
        kChannelCount,
        kBitsPerSample32,
        kBitsPerSample32,
        kMinSampleRate,
        kMaxSampleRate
    },
    {
        {
            sizeof(KSDATARANGE_AUDIO),
            0,
            0,
            0,
            STATICGUIDOF(KSDATAFORMAT_TYPE_AUDIO),
            STATICGUIDOF(KSDATAFORMAT_SUBTYPE_PCM),
            STATICGUIDOF(KSDATAFORMAT_SPECIFIER_WAVEFORMATEX)
        },
        kChannelCount,
        kBitsPerSample16,
        kBitsPerSample16,
        kMinSampleRate,
        kMaxSampleRate
    }
};

PKSDATARANGE g_pin_data_range_ptrs[] = {
    reinterpret_cast<PKSDATARANGE>(&g_pin_data_ranges[0]),
    reinterpret_cast<PKSDATARANGE>(&g_pin_data_ranges[1]),
};

KSDATARANGE g_bridge_data_ranges[] = {
    {
        sizeof(KSDATARANGE),
        0,
        0,
        0,
        STATICGUIDOF(KSDATAFORMAT_TYPE_AUDIO),
        STATICGUIDOF(KSDATAFORMAT_SUBTYPE_ANALOG),
        STATICGUIDOF(KSDATAFORMAT_SPECIFIER_NONE)
    }
};

PKSDATARANGE g_bridge_data_range_ptrs[] = {
    &g_bridge_data_ranges[0],
};

PCPIN_DESCRIPTOR g_render_pins[] = {
    {
        1, 1, 0,
        nullptr,
        {
            0, nullptr, 0, nullptr,
            SIZEOF_ARRAY(g_pin_data_range_ptrs), g_pin_data_range_ptrs,
            KSPIN_DATAFLOW_IN,
            KSPIN_COMMUNICATION_SINK,
            &KSCATEGORY_AUDIO,
            nullptr,
            0
        }
    },
    {
        0, 0, 0,
        nullptr,
        {
            0, nullptr, 0, nullptr,
            SIZEOF_ARRAY(g_bridge_data_range_ptrs), g_bridge_data_range_ptrs,
            KSPIN_DATAFLOW_OUT,
            KSPIN_COMMUNICATION_NONE,
            &KSNODETYPE_LINE_CONNECTOR,
            nullptr,
            0
        }
    }
};

PCPIN_DESCRIPTOR g_capture_pins[] = {
    {
        1, 1, 0,
        nullptr,
        {
            0, nullptr, 0, nullptr,
            SIZEOF_ARRAY(g_pin_data_range_ptrs), g_pin_data_range_ptrs,
            KSPIN_DATAFLOW_OUT,
            KSPIN_COMMUNICATION_SINK,
            &KSCATEGORY_AUDIO,
            nullptr,
            0
        }
    },
    {
        0, 0, 0,
        nullptr,
        {
            0, nullptr, 0, nullptr,
            SIZEOF_ARRAY(g_bridge_data_range_ptrs), g_bridge_data_range_ptrs,
            KSPIN_DATAFLOW_IN,
            KSPIN_COMMUNICATION_NONE,
            &KSNODETYPE_MICROPHONE,
            nullptr,
            0
        }
    }
};

PCCONNECTION_DESCRIPTOR g_render_connections[] = {
    { PCFILTER_NODE, 0, PCFILTER_NODE, 1 }
};

PCCONNECTION_DESCRIPTOR g_capture_connections[] = {
    { PCFILTER_NODE, 1, PCFILTER_NODE, 0 }
};

PCFILTER_DESCRIPTOR g_render_filter_desc = {
    0,
    nullptr,
    sizeof(PCPIN_DESCRIPTOR),
    SIZEOF_ARRAY(g_render_pins),
    g_render_pins,
    0, 0, nullptr,
    SIZEOF_ARRAY(g_render_connections),
    g_render_connections,
    0, nullptr
};

PCFILTER_DESCRIPTOR g_capture_filter_desc = {
    0,
    nullptr,
    sizeof(PCPIN_DESCRIPTOR),
    SIZEOF_ARRAY(g_capture_pins),
    g_capture_pins,
    0, 0, nullptr,
    SIZEOF_ARRAY(g_capture_connections),
    g_capture_connections,
    0, nullptr
};

} // namespace

//=============================================================================
// CVoxClixWaveRTMiniport
//=============================================================================

CVoxClixWaveRTMiniport::CVoxClixWaveRTMiniport(
    PUNKNOWN outer,
    VoxClixStreamDirection direction,
    VoxClixSharedAdapterContext* shared_ctx
)
    : CUnknown(outer),
      direction_(direction),
      shared_ctx_(shared_ctx),
      port_(nullptr) {}

CVoxClixWaveRTMiniport::~CVoxClixWaveRTMiniport() {
    if (port_) {
        port_->Release();
        port_ = nullptr;
    }
}

STDMETHODIMP CVoxClixWaveRTMiniport::NonDelegatingQueryInterface(
    _In_ REFIID riid,
    _COM_Outptr_ PVOID* object
) {
    if (!object) {
        return STATUS_INVALID_PARAMETER;
    }
    if (IsEqualGUIDAligned(riid, IID_IUnknown)) {
        *object = static_cast<PUNKNOWN>(static_cast<PMINIPORTWAVERT>(this));
    } else if (IsEqualGUIDAligned(riid, IID_IMiniport) ||
               IsEqualGUIDAligned(riid, IID_IMiniportWaveRT)) {
        *object = static_cast<PMINIPORTWAVERT>(this);
    } else {
        *object = nullptr;
        return STATUS_INVALID_PARAMETER;
    }
    static_cast<PUNKNOWN>(*object)->AddRef();
    return STATUS_SUCCESS;
}

STDMETHODIMP CVoxClixWaveRTMiniport::Init(
    _In_ PUNKNOWN unknown_adapter,
    _In_ PRESOURCELIST resource_list,
    _In_ PPORTWAVERT port
) {
    UNREFERENCED_PARAMETER(unknown_adapter);
    UNREFERENCED_PARAMETER(resource_list);

    if (!port || !shared_ctx_) {
        return STATUS_INVALID_PARAMETER;
    }
    port_ = port;
    port_->AddRef();
    return STATUS_SUCCESS;
}

STDMETHODIMP CVoxClixWaveRTMiniport::GetDescription(_Out_ PPCFILTER_DESCRIPTOR* description) {
    if (!description) {
        return STATUS_INVALID_PARAMETER;
    }
    *description = (direction_ == VoxClixStreamDirection::Render)
                       ? &g_render_filter_desc
                       : &g_capture_filter_desc;
    return STATUS_SUCCESS;
}

STDMETHODIMP CVoxClixWaveRTMiniport::DataRangeIntersection(
    _In_ ULONG pin_id,
    _In_ PKSDATARANGE client_data_range,
    _In_ PKSDATARANGE my_data_range,
    _In_ ULONG output_buffer_length,
    _Out_writes_bytes_to_opt_(output_buffer_length, *resultant_format_length) PVOID resultant_format,
    _Out_ PULONG resultant_format_length
) {
    UNREFERENCED_PARAMETER(pin_id);
    UNREFERENCED_PARAMETER(client_data_range);
    UNREFERENCED_PARAMETER(my_data_range);
    UNREFERENCED_PARAMETER(output_buffer_length);
    UNREFERENCED_PARAMETER(resultant_format);
    UNREFERENCED_PARAMETER(resultant_format_length);
    return STATUS_NOT_IMPLEMENTED;
}

STDMETHODIMP CVoxClixWaveRTMiniport::GetDeviceDescription(_Out_ PDEVICE_DESCRIPTION device_description) {
    if (!device_description) {
        return STATUS_INVALID_PARAMETER;
    }
    RtlZeroMemory(device_description, sizeof(DEVICE_DESCRIPTION));
    device_description->Master = TRUE;
    device_description->ScatterGather = TRUE;
    device_description->Dma32BitAddresses = TRUE;
    device_description->InterfaceType = PCIBus;
    device_description->MaximumLength = 0x10000;
    return STATUS_SUCCESS;
}

STDMETHODIMP CVoxClixWaveRTMiniport::NewStream(
    _Out_ PMINIPORTWAVERTSTREAM* out_stream,
    _In_ PPORTWAVERTSTREAM port_stream,
    _In_ ULONG pin,
    _In_ BOOLEAN capture,
    _In_ PKSDATAFORMAT data_format
) {
    UNREFERENCED_PARAMETER(pin);
    UNREFERENCED_PARAMETER(capture);

    if (!out_stream || !port_stream || !data_format) {
        return STATUS_INVALID_PARAMETER;
    }

    auto* stream = new (NonPagedPoolNx, VOXCLIX_POOL_TAG)
        CVoxClixWaveRTStream(nullptr, this, port_stream, direction_);
    if (!stream) {
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    NTSTATUS status = stream->Init(data_format);
    if (!NT_SUCCESS(status)) {
        stream->Release();
        return status;
    }

    *out_stream = static_cast<PMINIPORTWAVERTSTREAM>(stream);
    (*out_stream)->AddRef();
    stream->Release();
    return STATUS_SUCCESS;
}

//=============================================================================
// CVoxClixWaveRTStream
//=============================================================================

CVoxClixWaveRTStream::CVoxClixWaveRTStream(
    PUNKNOWN outer,
    CVoxClixWaveRTMiniport* miniport,
    PPORTWAVERTSTREAM port_stream,
    VoxClixStreamDirection direction
)
    : CUnknown(outer),
      miniport_(miniport),
      port_stream_(port_stream),
      direction_(direction),
      state_(KSSTATE_STOP),
      sample_rate_(kDefaultSampleRate),
      bits_per_sample_(kBitsPerSample32),
      block_align_(kChannelCount * (kBitsPerSample32 / 8)),
      dma_buffer_(nullptr),
      dma_mdl_(nullptr),
      dma_buffer_bytes_(0),
      byte_position_(0),
      dma_cursor_(0) {
    if (miniport_) {
        miniport_->AddRef();
    }
    if (port_stream_) {
        port_stream_->AddRef();
    }
    KeInitializeSpinLock(&lock_);
    KeInitializeTimer(&dpc_timer_);
    KeInitializeDpc(&dpc_, &CVoxClixWaveRTStream::DpcRoutine, this);
}

CVoxClixWaveRTStream::~CVoxClixWaveRTStream() {
    KeCancelTimer(&dpc_timer_);
    KeFlushQueuedDpcs();

    if (dma_mdl_) {
        FreeAudioBuffer(dma_mdl_, dma_buffer_bytes_);
    }
    if (port_stream_) {
        port_stream_->Release();
        port_stream_ = nullptr;
    }
    if (miniport_) {
        miniport_->Release();
        miniport_ = nullptr;
    }
}

STDMETHODIMP CVoxClixWaveRTStream::NonDelegatingQueryInterface(
    _In_ REFIID riid,
    _COM_Outptr_ PVOID* object
) {
    if (!object) {
        return STATUS_INVALID_PARAMETER;
    }
    if (IsEqualGUIDAligned(riid, IID_IUnknown)) {
        *object = static_cast<PUNKNOWN>(static_cast<PMINIPORTWAVERTSTREAM>(this));
    } else if (IsEqualGUIDAligned(riid, IID_IMiniportWaveRTStream)) {
        *object = static_cast<PMINIPORTWAVERTSTREAM>(this);
    } else {
        *object = nullptr;
        return STATUS_INVALID_PARAMETER;
    }
    static_cast<PUNKNOWN>(*object)->AddRef();
    return STATUS_SUCCESS;
}

NTSTATUS CVoxClixWaveRTStream::Init(_In_ PKSDATAFORMAT data_format) {
    return SetFormat(data_format);
}

STDMETHODIMP CVoxClixWaveRTStream::SetFormat(_In_ PKSDATAFORMAT format) {
    if (!format || format->FormatSize < sizeof(KSDATAFORMAT_WAVEFORMATEX)) {
        return STATUS_INVALID_PARAMETER;
    }
    const auto* wfx_fmt = reinterpret_cast<const KSDATAFORMAT_WAVEFORMATEX*>(format);
    const WAVEFORMATEX& wfx = wfx_fmt->WaveFormatEx;

    if (wfx.nChannels != kChannelCount ||
        (wfx.nSamplesPerSec != 44100 && wfx.nSamplesPerSec != 48000) ||
        (wfx.wBitsPerSample != 16 && wfx.wBitsPerSample != 32)) {
        return STATUS_INVALID_PARAMETER;
    }

    KIRQL old_irql;
    KeAcquireSpinLock(&lock_, &old_irql);
    sample_rate_ = wfx.nSamplesPerSec;
    bits_per_sample_ = wfx.wBitsPerSample;
    block_align_ = wfx.nBlockAlign;
    KeReleaseSpinLock(&lock_, old_irql);
    return STATUS_SUCCESS;
}

STDMETHODIMP CVoxClixWaveRTStream::AllocateAudioBuffer(
    _In_ ULONG requested_size,
    _Out_ PMDL* audio_buffer_mdl,
    _Out_ ULONG* actual_size,
    _Out_ ULONG* offset_from_first_page,
    _Out_ MEMORY_CACHING_TYPE* cache_type
) {
    if (!audio_buffer_mdl || !actual_size || !offset_from_first_page || !cache_type) {
        return STATUS_INVALID_PARAMETER;
    }

    const ULONG aligned_size = (requested_size < PAGE_SIZE)
                                   ? PAGE_SIZE
                                   : ((requested_size + PAGE_SIZE - 1) & ~(PAGE_SIZE - 1));

    PHYSICAL_ADDRESS low = { 0 };
    PHYSICAL_ADDRESS high;
    high.QuadPart = -1;
    PHYSICAL_ADDRESS boundary = { 0 };

    PMDL mdl = port_stream_->AllocatePagesForMdl(high, aligned_size);
    if (!mdl) {
        UNREFERENCED_PARAMETER(low);
        UNREFERENCED_PARAMETER(boundary);
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    PVOID mapped = MmGetSystemAddressForMdlSafe(mdl, NormalPagePriority | MdlMappingNoExecute);
    if (!mapped) {
        port_stream_->FreePagesFromMdl(mdl);
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    RtlZeroMemory(mapped, aligned_size);
    dma_mdl_ = mdl;
    dma_buffer_ = static_cast<PUCHAR>(mapped);
    dma_buffer_bytes_ = aligned_size;
    dma_cursor_ = 0;
    byte_position_ = 0;

    *audio_buffer_mdl = mdl;
    *actual_size = aligned_size;
    *offset_from_first_page = 0;
    *cache_type = MmCached;
    return STATUS_SUCCESS;
}

STDMETHODIMP_(VOID) CVoxClixWaveRTStream::FreeAudioBuffer(
    _In_opt_ PMDL audio_buffer_mdl,
    _In_ ULONG buffer_size
) {
    UNREFERENCED_PARAMETER(buffer_size);
    if (audio_buffer_mdl) {
        port_stream_->FreePagesFromMdl(audio_buffer_mdl);
    }
    if (audio_buffer_mdl == dma_mdl_) {
        dma_mdl_ = nullptr;
        dma_buffer_ = nullptr;
        dma_buffer_bytes_ = 0;
    }
}

STDMETHODIMP_(VOID) CVoxClixWaveRTStream::GetHWLatency(_Out_ KSRTAUDIO_HWLATENCY* hw_latency) {
    if (!hw_latency) {
        return;
    }
    hw_latency->FifoSize = 0;
    hw_latency->ChipsetDelay = 0;
    hw_latency->CodecDelay = 0;
}

STDMETHODIMP CVoxClixWaveRTStream::GetPositionRegister(_Out_ KSRTAUDIO_HWREGISTER* register_info) {
    UNREFERENCED_PARAMETER(register_info);
    return STATUS_UNSUCCESSFUL;
}

STDMETHODIMP CVoxClixWaveRTStream::GetClockRegister(_Out_ KSRTAUDIO_HWREGISTER* register_info) {
    UNREFERENCED_PARAMETER(register_info);
    return STATUS_UNSUCCESSFUL;
}

STDMETHODIMP CVoxClixWaveRTStream::GetPosition(_Out_ PKSAUDIO_POSITION position) {
    if (!position) {
        return STATUS_INVALID_PARAMETER;
    }
    KIRQL old_irql;
    KeAcquireSpinLock(&lock_, &old_irql);
    position->PlayOffset = byte_position_;
    position->WriteOffset = byte_position_;
    KeReleaseSpinLock(&lock_, old_irql);
    return STATUS_SUCCESS;
}

STDMETHODIMP CVoxClixWaveRTStream::SetState(_In_ KSSTATE state) {
    KIRQL old_irql;
    KeAcquireSpinLock(&lock_, &old_irql);
    const KSSTATE prev = state_;
    state_ = state;

    if (state == KSSTATE_RUN && prev != KSSTATE_RUN) {
        LARGE_INTEGER due;
        due.QuadPart = -10000LL * kDpcPeriodMs;
        KeSetTimerEx(&dpc_timer_, due, kDpcPeriodMs, &dpc_);
    } else if (state != KSSTATE_RUN && prev == KSSTATE_RUN) {
        KeCancelTimer(&dpc_timer_);
        if (state == KSSTATE_STOP) {
            dma_cursor_ = 0;
            byte_position_ = 0;
        }
    }
    KeReleaseSpinLock(&lock_, old_irql);
    return STATUS_SUCCESS;
}

VOID CVoxClixWaveRTStream::DpcRoutine(
    _In_ PKDPC dpc,
    _In_opt_ PVOID deferred_context,
    _In_opt_ PVOID system_arg1,
    _In_opt_ PVOID system_arg2
) {
    UNREFERENCED_PARAMETER(dpc);
    UNREFERENCED_PARAMETER(system_arg1);
    UNREFERENCED_PARAMETER(system_arg2);

    auto* self = static_cast<CVoxClixWaveRTStream*>(deferred_context);
    if (self) {
        self->PumpAudioBlock();
    }
}

void CVoxClixWaveRTStream::PumpAudioBlock() {
    KIRQL old_irql;
    KeAcquireSpinLock(&lock_, &old_irql);

    if (state_ != KSSTATE_RUN || !dma_buffer_ || dma_buffer_bytes_ == 0 || !miniport_) {
        KeReleaseSpinLock(&lock_, old_irql);
        return;
    }

    auto* shared = miniport_->SharedContext();
    const ULONG frames_per_tick = (sample_rate_ * static_cast<ULONG>(kDpcPeriodMs)) / 1000;

    // Stack-allocated small stereo float scratch buffer (max 256 frames * 2 = 512 floats = 2048 bytes).
    float scratch[512];
    const ULONG safe_frames = (frames_per_tick <= 256) ? frames_per_tick : 256;
    const ULONG bytes_processed = safe_frames * block_align_;

    if (direction_ == VoxClixStreamDirection::Render) {
        for (ULONG f = 0; f < safe_frames; ++f) {
            const ULONG byte_off = (dma_cursor_ + f * block_align_) % dma_buffer_bytes_;
            if (bits_per_sample_ == 32) {
                const float* src = reinterpret_cast<const float*>(dma_buffer_ + byte_off);
                scratch[f * 2] = src[0];
                scratch[f * 2 + 1] = src[1];
            } else {
                const SHORT* src = reinterpret_cast<const SHORT*>(dma_buffer_ + byte_off);
                scratch[f * 2] = static_cast<float>(src[0]) / 32768.0f;
                scratch[f * 2 + 1] = static_cast<float>(src[1]) / 32768.0f;
            }
        }
        shared->loopback_ring.WriteFrames(scratch, safe_frames);
    } else {
        shared->loopback_ring.ReadFrames(scratch, safe_frames);
        for (ULONG f = 0; f < safe_frames; ++f) {
            const ULONG byte_off = (dma_cursor_ + f * block_align_) % dma_buffer_bytes_;
            if (bits_per_sample_ == 32) {
                float* dst = reinterpret_cast<float*>(dma_buffer_ + byte_off);
                dst[0] = scratch[f * 2];
                dst[1] = scratch[f * 2 + 1];
            } else {
                SHORT* dst = reinterpret_cast<SHORT*>(dma_buffer_ + byte_off);
                auto to_i16 = [](float v) -> SHORT {
                    if (v > 1.0f) v = 1.0f;
                    if (v < -1.0f) v = -1.0f;
                    return static_cast<SHORT>(v * 32767.0f);
                };
                dst[0] = to_i16(scratch[f * 2]);
                dst[1] = to_i16(scratch[f * 2 + 1]);
            }
        }
    }

    dma_cursor_ = (dma_cursor_ + bytes_processed) % dma_buffer_bytes_;
    byte_position_ += bytes_processed;

    KeReleaseSpinLock(&lock_, old_irql);
}

//=============================================================================
// WDM / PortCls Entrypoints
//=============================================================================

static NTSTATUS RegisterWaveRTSubdevice(
    _In_ PDEVICE_OBJECT device_object,
    _In_ PRESOURCELIST resource_list,
    _In_ PWCHAR name,
    _In_ VoxClixStreamDirection direction,
    _In_ VoxClixSharedAdapterContext* shared_ctx
) {
    PPORT port = nullptr;
    NTSTATUS status = PcNewPort(&port, CLSID_PortWaveRT);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    auto* miniport = new (NonPagedPoolNx, VOXCLIX_POOL_TAG)
        CVoxClixWaveRTMiniport(nullptr, direction, shared_ctx);
    if (!miniport) {
        port->Release();
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    status = port->Init(device_object, nullptr, miniport, nullptr, resource_list);
    if (NT_SUCCESS(status)) {
        status = PcRegisterSubdevice(device_object, name, port);
    }

    miniport->Release();
    port->Release();
    return status;
}

extern "C" NTSTATUS VoxClixStartDevice(
    _In_ PDEVICE_OBJECT device_object,
    _In_ PIRP irp,
    _In_ PRESOURCELIST resource_list
) {
    UNREFERENCED_PARAMETER(irp);

    if (!g_shared_adapter_ctx) {
        g_shared_adapter_ctx = static_cast<VoxClixSharedAdapterContext*>(
            ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(VoxClixSharedAdapterContext), VOXCLIX_POOL_TAG)
        );
        if (!g_shared_adapter_ctx) {
            return STATUS_INSUFFICIENT_RESOURCES;
        }
        g_shared_adapter_ctx->loopback_ring.Reset();
        g_shared_adapter_ctx->active_render_streams = 0;
        g_shared_adapter_ctx->active_capture_streams = 0;
    }

    NTSTATUS status = RegisterWaveRTSubdevice(
        device_object,
        resource_list,
        const_cast<PWCHAR>(L"VoxClixWaveRender"),
        VoxClixStreamDirection::Render,
        g_shared_adapter_ctx
    );
    if (!NT_SUCCESS(status)) {
        return status;
    }

    return RegisterWaveRTSubdevice(
        device_object,
        resource_list,
        const_cast<PWCHAR>(L"VoxClixWaveCapture"),
        VoxClixStreamDirection::Capture,
        g_shared_adapter_ctx
    );
}

extern "C" NTSTATUS VoxClixAddDevice(
    _In_ PDRIVER_OBJECT driver_object,
    _In_ PDEVICE_OBJECT physical_device_object
) {
    return PcAddAdapterDevice(
        driver_object,
        physical_device_object,
        VoxClixStartDevice,
        4,
        0
    );
}

extern "C" NTSTATUS DriverEntry(
    _In_ PDRIVER_OBJECT driver_object,
    _In_ PUNICODE_STRING registry_path
) {
    return PcInitializeAdapterDriver(
        driver_object,
        registry_path,
        VoxClixAddDevice
    );
}
