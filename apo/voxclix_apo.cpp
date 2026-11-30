// Experimental Windows Audio Processing Object (APO) Module for VoxClix.
//
// Injects soundboard audio stored in a lock-free shared-memory ring buffer
// (`Local\VoxClixApoAudioRing`) directly into a physical capture endpoint pipeline
// without requiring a Virtual Audio Cable driver.
//
// Build requirements: Windows SDK + Windows Driver Kit (WDK) + MSVC (C++20).

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <unknwn.h>
#include <audioenginebaseapo.h>
#include <audioengineextensionapo.h>
#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <cstring>

namespace voxclix::apo {

// {9B8C2F40-7C1D-4D62-A4E9-5F883B1201A0}
static const GUID CLSID_VoxClixApo = {
    0x9b8c2f40, 0x7c1d, 0x4d62, {0xa4, 0xe9, 0x5f, 0x88, 0x3b, 0x12, 0x01, 0xa0}
};

constexpr wchar_t kSharedRingName[] = L"Local\\VoxClixApoAudioRing";
constexpr uint32_t kRingCapacityFrames = 48000; // 1 second @ 48 kHz stereo float

struct SharedAudioRingHeader {
    uint32_t magic;       // 'VXCX' (0x58435856)
    uint32_t sampleRate;  // Expected 48000
    uint32_t channels;    // Expected 2 (stereo)
    uint32_t capacity;    // Frame capacity
    std::atomic<uint64_t> writeCursor;
    std::atomic<uint64_t> readCursor;
    float sfxGain;
    float samples[kRingCapacityFrames * 2];
};

inline float SoftClipSample(float x) noexcept {
    if (!std::isfinite(x)) {
        return 0.0f;
    }
    const float absX = std::fabs(x);
    if (absX <= 0.9f) {
        return x;
    }
    const float sign = (x < 0.0f) ? -1.0f : 1.0f;
    return sign * (0.9f + 0.1f * std::tanh((absX - 0.9f) * 10.0f));
}

class VoxClixApo final : public CBaseAudioProcessingObject {
public:
    VoxClixApo()
        : CBaseAudioProcessingObject(GetRegistrationProps()),
          m_refCount(1),
          m_mapHandle(nullptr),
          m_ring(nullptr),
          m_channels(2) {}

    ~VoxClixApo() override {
        CloseSharedRing();
    }

    // IUnknown
    IFACEMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) {
            return E_POINTER;
        }
        if (riid == __uuidof(IUnknown) ||
            riid == __uuidof(IAudioProcessingObject) ||
            riid == __uuidof(IAudioProcessingObjectRT) ||
            riid == __uuidof(IAudioProcessingObjectConfiguration)) {
            *ppv = static_cast<IAudioProcessingObject*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }

    IFACEMETHODIMP_(ULONG) AddRef() override {
        return static_cast<ULONG>(m_refCount.fetch_add(1, std::memory_order_relaxed) + 1);
    }

    IFACEMETHODIMP_(ULONG) Release() override {
        const ULONG next = static_cast<ULONG>(m_refCount.fetch_sub(1, std::memory_order_acq_rel) - 1);
        if (next == 0) {
            delete this;
        }
        return next;
    }

    // IAudioProcessingObjectConfiguration
    IFACEMETHODIMP LockForProcess(
        UINT32 u32NumInputConnections,
        APO_CONNECTION_DESCRIPTOR** ppInputConnections,
        UINT32 u32NumOutputConnections,
        APO_CONNECTION_DESCRIPTOR** ppOutputConnections) override {
        const HRESULT hr = CBaseAudioProcessingObject::LockForProcess(
            u32NumInputConnections,
            ppInputConnections,
            u32NumOutputConnections,
            ppOutputConnections);
        if (FAILED(hr)) {
            return hr;
        }

        if (u32NumInputConnections > 0 && ppInputConnections && ppInputConnections[0]) {
            m_channels = std::max<uint32_t>(1, ppInputConnections[0]->pFormat->GetSamplesPerFrame());
        }
        OpenSharedRing();
        return S_OK;
    }

    IFACEMETHODIMP UnlockForProcess() override {
        CloseSharedRing();
        return CBaseAudioProcessingObject::UnlockForProcess();
    }

    // IAudioProcessingObjectRT (Real-time audio thread: no locks, no heap allocations)
    IFACEMETHODIMP_(void) APOProcess(
        UINT32 u32NumInputConnections,
        APO_CONNECTION_PROPERTY** ppInputConnections,
        UINT32 u32NumOutputConnections,
        APO_CONNECTION_PROPERTY** ppOutputConnections) override {
        if (u32NumInputConnections == 0 || u32NumOutputConnections == 0 ||
            !ppInputConnections || !ppOutputConnections) {
            return;
        }

        const auto* inConn = ppInputConnections[0];
        auto* outConn = ppOutputConnections[0];
        if (!inConn || !outConn) {
            return;
        }

        const float* inBuf = reinterpret_cast<const float*>(inConn->pBuffer);
        float* outBuf = reinterpret_cast<float*>(outConn->pBuffer);
        const UINT32 frames = inConn->u32ValidFrameCount;

        outConn->u32ValidFrameCount = frames;
        outConn->u32BufferFlags = inConn->u32BufferFlags;

        if (!inBuf || !outBuf || frames == 0) {
            return;
        }

        const bool hasValidRing =
            m_ring != nullptr &&
            m_ring->magic == 0x58435856u &&
            m_ring->channels == 2 &&
            m_ring->capacity == kRingCapacityFrames;

        if (!hasValidRing) {
            if (outBuf != inBuf) {
                std::memcpy(outBuf, inBuf, static_cast<size_t>(frames) * m_channels * sizeof(float));
            }
            return;
        }

        uint64_t readIdx = m_ring->readCursor.load(std::memory_order_acquire);
        const uint64_t writeIdx = m_ring->writeCursor.load(std::memory_order_acquire);
        const float gain = std::clamp(m_ring->sfxGain, 0.0f, 2.0f);

        for (UINT32 f = 0; f < frames; ++f) {
            float sfxL = 0.0f;
            float sfxR = 0.0f;
            if (readIdx < writeIdx) {
                const uint32_t slot = static_cast<uint32_t>(readIdx % kRingCapacityFrames);
                sfxL = m_ring->samples[slot * 2] * gain;
                sfxR = m_ring->samples[slot * 2 + 1] * gain;
                ++readIdx;
            }

            const float sfxMono = 0.5f * (sfxL + sfxR);
            for (UINT32 ch = 0; ch < m_channels; ++ch) {
                const size_t idx = static_cast<size_t>(f) * m_channels + ch;
                const float sfx = (m_channels == 1) ? sfxMono : ((ch == 0) ? sfxL : (ch == 1 ? sfxR : 0.0f));
                outBuf[idx] = SoftClipSample(inBuf[idx] + sfx);
            }
        }

        m_ring->readCursor.store(readIdx, std::memory_order_release);
    }

private:
    static const APO_REG_PROPERTIES* GetRegistrationProps() {
        static APO_REG_PROPERTIES props{};
        props.clsid = CLSID_VoxClixApo;
        props.Flags = static_cast<APO_FLAG>(APO_FLAG_INPLACE | APO_FLAG_FRAMESPERSECOND_MUST_MATCH);
        props.u32MinInputConnections = 1;
        props.u32MaxInputConnections = 1;
        props.u32MinOutputConnections = 1;
        props.u32MaxOutputConnections = 1;
        props.u32MaxInstances = 16;
        props.u32NumAPOInterfaces = 1;
        props.iidAPOInterfaceList[0] = __uuidof(IAudioProcessingObject);
        return &props;
    }

    void OpenSharedRing() {
        if (m_ring) {
            return;
        }
        m_mapHandle = OpenFileMappingW(FILE_MAP_ALL_ACCESS, FALSE, kSharedRingName);
        if (m_mapHandle) {
            m_ring = static_cast<SharedAudioRingHeader*>(
                MapViewOfFile(m_mapHandle, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(SharedAudioRingHeader)));
        }
    }

    void CloseSharedRing() {
        if (m_ring) {
            UnmapViewOfFile(m_ring);
            m_ring = nullptr;
        }
        if (m_mapHandle) {
            CloseHandle(m_mapHandle);
            m_mapHandle = nullptr;
        }
    }

    std::atomic<long> m_refCount;
    HANDLE m_mapHandle;
    SharedAudioRingHeader* m_ring;
    uint32_t m_channels;
};

class VoxClixApoFactory final : public IClassFactory {
public:
    IFACEMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) {
            return E_POINTER;
        }
        if (riid == __uuidof(IUnknown) || riid == __uuidof(IClassFactory)) {
            *ppv = static_cast<IClassFactory*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }

    IFACEMETHODIMP_(ULONG) AddRef() override { return 2; }
    IFACEMETHODIMP_(ULONG) Release() override { return 1; }

    IFACEMETHODIMP CreateInstance(IUnknown* pUnkOuter, REFIID riid, void** ppv) override {
        if (pUnkOuter != nullptr) {
            return CLASS_E_NOAGGREGATION;
        }
        auto* apo = new (std::nothrow) VoxClixApo();
        if (!apo) {
            return E_OUTOFMEMORY;
        }
        const HRESULT hr = apo->QueryInterface(riid, ppv);
        apo->Release();
        return hr;
    }

    IFACEMETHODIMP LockServer(BOOL) override { return S_OK; }
};

static VoxClixApoFactory g_factory;

} // namespace voxclix::apo

extern "C" BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID) {
    return TRUE;
}

extern "C" HRESULT __stdcall DllCanUnloadNow() {
    return S_FALSE;
}

extern "C" HRESULT __stdcall DllGetClassObject(REFCLSID rclsid, REFIID riid, LPVOID* ppv) {
    if (rclsid == voxclix::apo::CLSID_VoxClixApo) {
        return voxclix::apo::g_factory.QueryInterface(riid, ppv);
    }
    return CLASS_E_CLASSNOTAVAILABLE;
}
