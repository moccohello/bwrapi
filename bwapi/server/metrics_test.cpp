#include "metrics.h"
#include "bwapi44_check.h"

#include <chrono>
#include <cmath>

namespace {

bool near(double value, double expected) {
  return std::abs(value - expected) < 1e-9;
}

}  // namespace

int main() {
  using BWRAPI::Bwapi44::Bwapi44FrameMetrics;
  using BWRAPI::Bwapi44::Test::finish;
  using namespace std::chrono_literals;

  Bwapi44FrameMetrics metrics;
  const auto start = Bwapi44FrameMetrics::Clock::time_point{};
  metrics.on_frame(100, start);
  CHECK(metrics.fps() == 0 && near(metrics.average_fps(), 0.0));

  metrics.on_frame(102, start + 500ms);
  metrics.on_frame(106, start + 1500ms);
  CHECK(metrics.fps() == 4 && near(metrics.average_fps(), 2.04));

  metrics.leave_match();
  CHECK(metrics.fps() == 4 && near(metrics.average_fps(), 2.04));
  metrics.on_frame(900, start + 2500ms);
  CHECK(metrics.fps() == 0 && near(metrics.average_fps(), 0.0));
  metrics.on_frame(901, start + 2600ms);
  CHECK(metrics.fps() == 10 && near(metrics.average_fps(), 3.0));
  return finish();
}
