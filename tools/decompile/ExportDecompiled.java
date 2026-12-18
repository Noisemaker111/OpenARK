// Writes every function of the open program as decompiled C, one file per class or namespace
// (`<out>/src/<bucket>/<Class>.c`), and `<out>/index.tsv`: `qualified name, address, file, line,
// line count, signature` per function, which `openark pdb src <fn>` reads. Run by Ghidra headless
// after analysis (`openark decompile`): analyzeHeadless ... -postScript ExportDecompiled.java <out>.
//@category OpenARK
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.decompiler.parallel.DecompileConfigurer;
import ghidra.app.decompiler.parallel.DecompilerCallback;
import ghidra.app.decompiler.parallel.ParallelDecompiler;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.listing.Function;
import ghidra.program.model.symbol.Namespace;
import ghidra.util.task.TaskMonitor;
import java.io.BufferedWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

public class ExportDecompiled extends GhidraScript {
    /** One decompiled function. */
    record Out(String name, String owner, String address, String signature, String c) {}

    /** The top-level class or namespace a function belongs to; `global` for none. */
    static String owner(Function f) {
        Namespace ns = f.getParentNamespace();
        if (ns == null || ns.isGlobal()) return "global";
        while (ns.getParentNamespace() != null && !ns.getParentNamespace().isGlobal()) ns = ns.getParentNamespace();
        return ns.getName();
    }

    /** A file name for a class: letters, digits and `_` only, at most 120 characters. */
    static String fileName(String owner) {
        String s = owner.replaceAll("[^A-Za-z0-9_]", "_");
        return s.length() > 120 ? s.substring(0, 120) : s;
    }

    static String bucket(String file) {
        char c = Character.toLowerCase(file.charAt(0));
        return Character.isLetter(c) ? String.valueOf(c) : "other";
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        Path out = Paths.get(args.length > 0 ? args[0] : "decompiled");
        int timeout = args.length > 1 ? Integer.parseInt(args[1]) : 60;
        List<Function> fns = new ArrayList<>();
        for (Function f : currentProgram.getFunctionManager().getFunctions(true)) {
            if (!f.isThunk() && !f.isExternal()) fns.add(f);
        }
        println("decompiling " + fns.size() + " functions into " + out);
        DecompileConfigurer configure = (DecompInterface d) -> {
            d.toggleCCode(true);
            d.toggleSyntaxTree(false);
            d.setSimplificationStyle("decompile");
            DecompileOptions o = new DecompileOptions();
            o.grabFromProgram(currentProgram);
            d.setOptions(o);
        };
        final int total = fns.size();
        final java.util.concurrent.atomic.AtomicInteger done = new java.util.concurrent.atomic.AtomicInteger();
        final long start = System.currentTimeMillis();
        final java.util.concurrent.atomic.AtomicLong lastLine = new java.util.concurrent.atomic.AtomicLong(start);
        DecompilerCallback<Out> callback = new DecompilerCallback<>(currentProgram, configure) {
            @Override
            public Out process(DecompileResults r, TaskMonitor m) {
                int n = done.incrementAndGet();
                long now = System.currentTimeMillis();
                long prev = lastLine.get();
                // One progress line every 15 s (done/total, rate, ETA), so a watcher always sees it moving.
                if (now - prev >= 15000 && lastLine.compareAndSet(prev, now)) {
                    double secs = (now - start) / 1000.0;
                    double rate = n / Math.max(secs, 0.001);
                    long eta = rate > 0 ? (long) ((total - n) / rate) : -1;
                    System.out.println(String.format("decompile progress: %d/%d functions (%.1f%%), %.0f/s, %d s elapsed, ETA %d s",
                        n, total, 100.0 * n / total, rate, (long) secs, eta));
                    System.out.flush();
                }
                Function f = r.getFunction();
                String c = r.decompileCompleted() && r.getDecompiledFunction() != null
                    ? r.getDecompiledFunction().getC()
                    : "// not decompiled: " + r.getErrorMessage() + "\n";
                return new Out(f.getName(true), owner(f), f.getEntryPoint().toString(), f.getSignature().getPrototypeString(), c);
            }
        };
        callback.setTimeout(timeout);
        if (args.length >= 3) {
            try {
                String hash = currentProgram.getExecutableSHA256();
                if (!args[2].equalsIgnoreCase(hash)) throw new IllegalStateException("Project/executable hash mismatch");
                boolean smoke = args.length > 3 && args[3].equals("smoke");
                Path dir = out.resolve("parts-" + hash);
                Files.createDirectories(dir);
                Path pending = dir.resolve("index.pending");
                int failures = 0;
                try (var lockFile = java.nio.channels.FileChannel.open(dir.resolve("writer.lock"),
                        java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.WRITE);
                     var lock = lockFile.tryLock()) {
                    if (lock == null) throw new IllegalStateException("Export already running");
                    try (var index = Files.newBufferedWriter(pending)) {
                        for (int i = 0; i < total; ) {
                            int end = Math.min(total, i == 0 ? 1 : i + 512);
                            String key = i + "-" + fns.get(i).getEntryPoint();
                            Path file = dir.resolve(key + ".c"), rows = dir.resolve(key + ".tsv");
                            if (!Files.exists(rows) || !Files.exists(file)) {
                                var batch = fns.subList(i, end);
                                var results = ParallelDecompiler.decompileFunctions(callback, batch, monitor);
                                monitor.checkCancelled();
                                if (results.size() != batch.size()) throw new IllegalStateException("Incomplete batch " + key);
                                var seen = new java.util.HashSet<String>();
                                for (Function f : batch) seen.add(f.getEntryPoint().toString());
                                int line = 1;
                                StringBuilder table = new StringBuilder();
                                try (var code = Files.newBufferedWriter(file)) {
                                    for (Out o : results) {
                                        if (!seen.remove(o.address())) throw new IllegalStateException("Unexpected function " + o.address());
                                        String body = "// " + o.name() + " @ " + o.address() + "\n// " + o.signature() + "\n" + o.c() + "\n";
                                        int lines = (int)body.chars().filter(c -> c == '\n').count();
                                        code.write(body);
                                        table.append(o.name() + "\t" + o.address() + "\t" + dir.getFileName() + "/" + file.getFileName()
                                            + "\t" + line + "\t" + lines + "\t" + o.signature().replace('\t',' ') + "\n");
                                        line += lines;
                                    }
                                }
                                Files.writeString(dir.resolve("batch.tmp"), table);
                                Files.move(dir.resolve("batch.tmp"), rows, java.nio.file.StandardCopyOption.ATOMIC_MOVE);
                            } else done.addAndGet(end - i);
                            var saved = Files.readAllLines(rows);
                            if (saved.size() != end - i) throw new IllegalStateException("Bad checkpoint " + key);
                            for (String row : saved) { index.write(row); index.newLine(); }
                            try (var code = Files.lines(file)) {
                                failures += (int)code.filter(s -> s.startsWith("// not decompiled:")).count();
                            }
                            System.out.println("checkpoint " + end + "/" + total + ", failed bodies " + failures);
                            if (smoke) { System.out.println("SMOKE OK"); return; }
                            i = end;
                        }
                    }
                    Files.move(pending, out.resolve("index.tsv"), java.nio.file.StandardCopyOption.ATOMIC_MOVE);
                    System.out.println("EXPORT COMPLETE " + total + " failed bodies " + failures);
                }
            } finally { callback.dispose(); }
            return;
        }
        long t0 = System.currentTimeMillis();
        List<Out> results = ParallelDecompiler.decompileFunctions(callback, fns, monitor);
        callback.dispose();
        println("decompiled " + results.size() + " in " + (System.currentTimeMillis() - t0) / 1000 + " s");

        Map<String, List<Out>> byOwner = new TreeMap<>();
        for (Out o : results) byOwner.computeIfAbsent(o.owner(), k -> new ArrayList<>()).add(o);
        Files.createDirectories(out.resolve("src"));
        int failed = 0;
        try (BufferedWriter index = Files.newBufferedWriter(out.resolve("index.tsv"), StandardCharsets.UTF_8)) {
            for (Map.Entry<String, List<Out>> e : byOwner.entrySet()) {
                String file = fileName(e.getKey());
                String rel = "src/" + bucket(file) + "/" + file + ".c";
                Path p = out.resolve(rel);
                Files.createDirectories(p.getParent());
                List<Out> list = e.getValue();
                list.sort((a, b) -> a.name().compareTo(b.name()));
                StringBuilder text = new StringBuilder();
                int line = 1;
                for (Out o : list) {
                    String head = "// " + o.name() + " @ " + o.address() + "\n// " + o.signature() + "\n";
                    String body = head + o.c() + "\n";
                    int lines = (int) body.chars().filter(ch -> ch == '\n').count();
                    index.write(o.name() + "\t" + o.address() + "\t" + rel + "\t" + line + "\t" + lines + "\t" + o.signature().replace('\t', ' ') + "\n");
                    if (o.c().startsWith("// not decompiled")) failed++;
                    text.append(body);
                    line += lines;
                }
                Files.writeString(p, text, StandardCharsets.UTF_8);
            }
        }
        println("wrote " + byOwner.size() + " files, " + results.size() + " functions (" + failed + " not decompiled) to " + out);
    }
}
