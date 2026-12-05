// proctree: whole-tree memory/CPU of one or more root processes (metric M3).
//
// Usage: proctree [--json] [--responsible] <pid> [<pid>...]
//
// Walks every process on the machine once (proc_listallpids), builds the
// parent map (PROC_PIDTBSDINFO.pbi_ppid) and collects every descendant of the
// given roots. With --responsible it also adds processes whose *responsible*
// pid (responsibility_get_pid_responsible_for_pid, the same lookup Activity
// Monitor uses to attribute com.apple.WebKit.* XPC services to the app) is in
// the tree, plus their descendants.
//
// Per process: phys_footprint (what Activity Monitor calls "Memory" and what
// `footprint -p` reports as the total), resident size, user+system CPU time.
// Only same-uid processes are readable (that is all we start).
import Darwin
import Foundation

typealias RespFn = @convention(c) (pid_t) -> pid_t
let respFn: RespFn? = {
    guard let h = dlopen(nil, RTLD_NOW),
          let sym = dlsym(h, "responsibility_get_pid_responsible_for_pid") else { return nil }
    return unsafeBitCast(sym, to: RespFn.self)
}()

var timebase = mach_timebase_info_data_t()
mach_timebase_info(&timebase)
func absToNs(_ t: UInt64) -> UInt64 { t * UInt64(timebase.numer) / UInt64(timebase.denom) }

func allPids() -> [pid_t] {
    var n = proc_listallpids(nil, 0)
    if n <= 0 { return [] }
    var buf = [pid_t](repeating: 0, count: Int(n) + 256)
    n = buf.withUnsafeMutableBytes { proc_listallpids($0.baseAddress, Int32($0.count)) }
    return Array(buf.prefix(Int(max(n, 0)))).filter { $0 > 0 }
}

func ppidOf(_ pid: pid_t) -> pid_t? {
    var info = proc_bsdinfo()
    let sz = Int32(MemoryLayout<proc_bsdinfo>.size)
    let r = proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sz)
    return r == sz ? pid_t(info.pbi_ppid) : nil
}

func nameOf(_ pid: pid_t) -> String {
    var buf = [CChar](repeating: 0, count: 4096)
    if proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 { return String(cString: buf) }
    var nb = [CChar](repeating: 0, count: 256)
    proc_name(pid, &nb, UInt32(nb.count))
    return String(cString: nb)
}

struct Usage { var footprint: UInt64; var resident: UInt64; var cpuNs: UInt64 }
func usageOf(_ pid: pid_t) -> Usage? {
    var ri = rusage_info_v4()
    let r = withUnsafeMutablePointer(to: &ri) { p -> Int32 in
        p.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(pid, RUSAGE_INFO_V4, $0) }
    }
    if r != 0 { return nil }
    return Usage(footprint: ri.ri_phys_footprint, resident: ri.ri_resident_size,
                 cpuNs: absToNs(ri.ri_user_time + ri.ri_system_time))
}

var args = Array(CommandLine.arguments.dropFirst())
let wantJSON = args.contains("--json"); args.removeAll { $0 == "--json" }
let wantResp = args.contains("--responsible"); args.removeAll { $0 == "--responsible" }
let roots = Set(args.compactMap { pid_t($0) })
if roots.isEmpty {
    FileHandle.standardError.write("usage: proctree [--json] [--responsible] <pid>...\n".data(using: .utf8)!)
    exit(2)
}

let pids = allPids()
var parent: [pid_t: pid_t] = [:]
var children: [pid_t: [pid_t]] = [:]
for p in pids { if let pp = ppidOf(p) { parent[p] = pp; children[pp, default: []].append(p) } }

var tree = Set<pid_t>()
var via: [pid_t: String] = [:]
func addSubtree(_ root: pid_t, _ how: String) {
    var stack = [root]
    while let p = stack.popLast() {
        if tree.insert(p).inserted { via[p] = via[p] ?? how }
        for c in children[p] ?? [] where !tree.contains(c) { stack.append(c) }
    }
}
for r in roots where parent[r] != nil || pids.contains(r) { addSubtree(r, "root") }
if wantResp, let f = respFn {
    var changed = true
    while changed {
        changed = false
        for p in pids where !tree.contains(p) {
            let rp = f(p)
            if rp > 0 && rp != p && tree.contains(rp) { addSubtree(p, "responsible"); changed = true }
        }
    }
}

struct Row: Encodable {
    let pid: Int32; let ppid: Int32; let name: String; let via: String
    let physFootprint: UInt64; let resident: UInt64; let cpuNs: UInt64
}
var rows: [Row] = []
for p in tree.sorted() {
    guard let u = usageOf(p) else { continue }
    rows.append(Row(pid: p, ppid: parent[p] ?? 0, name: nameOf(p), via: via[p] ?? "",
                    physFootprint: u.footprint, resident: u.resident, cpuNs: u.cpuNs))
}
let total = rows.reduce(UInt64(0)) { $0 + $1.physFootprint }
let totalRes = rows.reduce(UInt64(0)) { $0 + $1.resident }
let totalCpu = rows.reduce(UInt64(0)) { $0 + $1.cpuNs }
struct Out: Encodable {
    let roots: [Int32]; let count: Int; let physFootprint: UInt64; let resident: UInt64; let cpuNs: UInt64
    let processes: [Row]
}
if wantJSON {
    let enc = JSONEncoder(); enc.outputFormatting = [.sortedKeys]
    let d = try! enc.encode(Out(roots: roots.sorted(), count: rows.count, physFootprint: total,
                                resident: totalRes, cpuNs: totalCpu, processes: rows))
    FileHandle.standardOutput.write(d); print()
} else {
    for r in rows {
        print(String(format: "%7d %7d %10.1f MB %10.1f MB %8.2f s  %@", r.pid, r.ppid,
                     Double(r.physFootprint) / 1048576, Double(r.resident) / 1048576,
                     Double(r.cpuNs) / 1e9, r.name))
    }
    print(String(format: "total: %d processes, phys_footprint %.1f MB, resident %.1f MB, cpu %.2f s",
                 rows.count, Double(total) / 1048576, Double(totalRes) / 1048576, Double(totalCpu) / 1e9))
}
