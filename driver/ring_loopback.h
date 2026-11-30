#pragma once

#ifdef _KERNEL_MODE
#include <ntddk.h>
#else
#include <atomic>
#include <cstdint>
#include <cstring>
#endif

namespace voxclix::driver {

// Power-of-two capacity in stereo frames: 8192 frames @ 48 kHz = ~170 ms jitter headroom.
constexpr unsigned long kLoopbackRingFrames = 8192;
constexpr unsigned long kLoopbackChannels = 2;
constexpr unsigned long kLoopbackRingSamples = kLoopbackRingFrames * kLoopbackChannels;
constexpr unsigned long kLoopbackFrameMask = kLoopbackRingFrames - 1;

// Lock-free single-producer / single-consumer (SPSC) loopback ring buffer.
// Render miniport writes stereo float32 frames; Capture miniport reads stereo float32 frames.
// Zero allocations and safe to run at DISPATCH_LEVEL inside WaveRT DPC callbacks.
struct VoxClixLoopbackRing {
    alignas(64) long write_frame_index;
    alignas(64) long read_frame_index;
    float samples[kLoopbackRingSamples];

    void Reset() {
#ifdef _KERNEL_MODE
        InterlockedExchange(&write_frame_index, 0);
        InterlockedExchange(&read_frame_index, 0);
        RtlZeroMemory(samples, sizeof(samples));
#else
        write_frame_index = 0;
        read_frame_index = 0;
        std::memset(samples, 0, sizeof(samples));
#endif
    }

    unsigned long AvailableFrames() const {
#ifdef _KERNEL_MODE
        const unsigned long w = static_cast<unsigned long>(InterlockedAdd(const_cast<long*>(&write_frame_index), 0));
        const unsigned long r = static_cast<unsigned long>(InterlockedAdd(const_cast<long*>(&read_frame_index), 0));
#else
        const unsigned long w = static_cast<unsigned long>(write_frame_index);
        const unsigned long r = static_cast<unsigned long>(read_frame_index);
#endif
        return w - r;
    }

    // Pushes stereo float32 interleaved frames from the Render stream.
    // If the ring overflows (no capture client consuming), advances read cursor to keep latency low.
    unsigned long WriteFrames(const float* src_interleaved, unsigned long frame_count) {
        if (!src_interleaved || frame_count == 0) {
            return 0;
        }
        unsigned long w = static_cast<unsigned long>(write_frame_index);
        unsigned long r = static_cast<unsigned long>(read_frame_index);

        const unsigned long used = w - r;
        const unsigned long free_frames = (used < kLoopbackRingFrames) ? (kLoopbackRingFrames - used) : 0;
        if (frame_count > free_frames) {
            // Drop oldest frames to bound maximum loopback latency.
            const unsigned long advance = frame_count - free_frames;
#ifdef _KERNEL_MODE
            InterlockedExchange(&read_frame_index, static_cast<long>(r + advance));
#else
            read_frame_index = static_cast<long>(r + advance);
#endif
        }

        for (unsigned long i = 0; i < frame_count; ++i) {
            const unsigned long slot = ((w + i) & kLoopbackFrameMask) * kLoopbackChannels;
            samples[slot] = src_interleaved[i * 2];
            samples[slot + 1] = src_interleaved[i * 2 + 1];
        }

#ifdef _KERNEL_MODE
        KeMemoryBarrier();
        InterlockedExchange(&write_frame_index, static_cast<long>(w + frame_count));
#else
        std::atomic_thread_fence(std::memory_order_release);
        write_frame_index = static_cast<long>(w + frame_count);
#endif
        return frame_count;
    }

    // Pops stereo float32 interleaved frames into the Capture stream; fills silence on underflow.
    unsigned long ReadFrames(float* dst_interleaved, unsigned long frame_count) {
        if (!dst_interleaved || frame_count == 0) {
            return 0;
        }
#ifdef _KERNEL_MODE
        const unsigned long w = static_cast<unsigned long>(InterlockedAdd(&write_frame_index, 0));
        KeMemoryBarrier();
#else
        const unsigned long w = static_cast<unsigned long>(write_frame_index);
        std::atomic_thread_fence(std::memory_order_acquire);
#endif
        const unsigned long r = static_cast<unsigned long>(read_frame_index);
        const unsigned long avail = w - r;
        const unsigned long to_copy = (avail < frame_count) ? avail : frame_count;

        for (unsigned long i = 0; i < to_copy; ++i) {
            const unsigned long slot = ((r + i) & kLoopbackFrameMask) * kLoopbackChannels;
            dst_interleaved[i * 2] = samples[slot];
            dst_interleaved[i * 2 + 1] = samples[slot + 1];
        }
        for (unsigned long i = to_copy; i < frame_count; ++i) {
            dst_interleaved[i * 2] = 0.0f;
            dst_interleaved[i * 2 + 1] = 0.0f;
        }

#ifdef _KERNEL_MODE
        InterlockedExchange(&read_frame_index, static_cast<long>(r + to_copy));
#else
        read_frame_index = static_cast<long>(r + to_copy);
#endif
        return to_copy;
    }
};

} // namespace voxclix::driver
