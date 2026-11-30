#include <cassert>
#include <cmath>
#include <iostream>
#include <vector>

#include "ring_loopback.h"

int main() {
    using namespace voxclix::driver;

    VoxClixLoopbackRing ring{};
    ring.Reset();
    assert(ring.AvailableFrames() == 0);

    // 1. Basic stereo write & read roundtrip
    std::vector<float> in_frames(480 * 2);
    for (size_t i = 0; i < 480; ++i) {
        in_frames[i * 2] = static_cast<float>(i) / 480.0f;
        in_frames[i * 2 + 1] = -static_cast<float>(i) / 480.0f;
    }
    assert(ring.WriteFrames(in_frames.data(), 480) == 480);
    assert(ring.AvailableFrames() == 480);

    std::vector<float> out_frames(480 * 2, 0.0f);
    assert(ring.ReadFrames(out_frames.data(), 480) == 480);
    assert(ring.AvailableFrames() == 0);

    for (size_t i = 0; i < 480 * 2; ++i) {
        assert(std::fabs(in_frames[i] - out_frames[i]) < 1e-6f);
    }

    // 2. Underflow fills silence cleanly
    std::vector<float> silence(64 * 2, 1.0f);
    assert(ring.ReadFrames(silence.data(), 64) == 0);
    for (float s : silence) {
        assert(s == 0.0f);
    }

    // 3. Wraparound across kLoopbackRingFrames boundary
    for (int block = 0; block < 40; ++block) {
        std::vector<float> blk(512 * 2, static_cast<float>(block) * 0.01f);
        ring.WriteFrames(blk.data(), 512);
        std::vector<float> rd(512 * 2, -1.0f);
        assert(ring.ReadFrames(rd.data(), 512) == 512);
        assert(std::fabs(rd[0] - static_cast<float>(block) * 0.01f) < 1e-6f);
    }

    // 4. Overflow bounds latency by advancing read cursor cleanly
    std::vector<float> big(1024 * 2, 0.5f);
    for (int i = 0; i < 12; ++i) {
        ring.WriteFrames(big.data(), 1024);
    }
    assert(ring.AvailableFrames() <= kLoopbackRingFrames);

    std::cout << "VoxClixLoopbackRing unit tests passed!" << std::endl;
    return 0;
}
