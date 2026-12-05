// sysstate: prints {"thermalState":..., "lowPowerMode":...} for env capture.
import Foundation
let p = ProcessInfo.processInfo
let names = ["nominal", "fair", "serious", "critical"]
let t = p.thermalState.rawValue
print("{\"thermalState\":\"\(t < names.count ? names[t] : String(t))\",\"lowPowerMode\":\(p.isLowPowerModeEnabled)}")
