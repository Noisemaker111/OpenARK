// Decompiles the functions matching one name (or address) from the kept, already analyzed Ghidra
// project (`openark pdb <server|client> src <name>`): no analysis, so seconds instead of the hours
// the whole exe takes. Writes `<out>`: for each match `// <name> @ <address>`, `// <signature>`,
// then its C, the same shape as ExportDecompiled.java's files. A name matches exactly (every
// overload), else by case-insensitive substring (at most 50, listed without C). Run:
// analyzeHeadless <project dir> job -process <exe> -noanalysis -readOnly
// -scriptPath tools/decompile -postScript DecompileOne.java <name|0xaddr> <out>
//@category OpenARK
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.script.GhidraScript;
import ghidra.app.decompiler.parallel.DecompilerCallback;
import ghidra.app.decompiler.parallel.ParallelDecompiler;
import ghidra.util.task.TaskMonitor;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;

public class DecompileOne extends GhidraScript {
    // Recovery has a much longer per-function budget. Publish each successful
    // body immediately, so one slow function cannot delay the other workers.
    private void recover(List<Function> hits, Path dir) throws Exception {
        var callback = new DecompilerCallback<String>(currentProgram, d -> {
            DecompileOptions o = new DecompileOptions();
            o.grabFromProgram(currentProgram);
            d.setOptions(o);
            d.toggleCCode(true);
            d.toggleSyntaxTree(false);
        }) {
            @Override
            public String process(DecompileResults r, TaskMonitor m) {
                Function f = r.getFunction();
                String address = f.getEntryPoint().toString();
                if (!r.decompileCompleted() || r.getDecompiledFunction() == null) {
                    System.out.println("retry " + address + " failed " + r.getErrorMessage());
                    return address;
                }
                String body = "// " + f.getName(true) + " @ " + address + "\n// "
                    + f.getSignature().getPrototypeString() + "\n" + r.getDecompiledFunction().getC() + "\n";
                try {
                    Path temp = Files.createTempFile(dir, "retry", ".tmp");
                    Files.writeString(temp,body);
                    Files.move(temp,dir.resolve(address+".c"),java.nio.file.StandardCopyOption.ATOMIC_MOVE);
                } catch (java.io.IOException e) { throw new java.io.UncheckedIOException(e); }
                System.out.println("retry " + address + " recovered");
                return address;
            }
        };
        callback.setTimeout(180);
        try {
            var results = ParallelDecompiler.decompileFunctions(callback,hits,monitor);
            monitor.checkCancelled();
            if (results.size() != hits.size()) throw new IllegalStateException("Incomplete recovery");
        } finally { callback.dispose(); }
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        String query = args[0];
        List<Function> hits = new ArrayList<>();
        int more = 0;
        boolean retry = query.equals("--retry");
        if (retry) {
            if (!currentProgram.getExecutableSHA256().equalsIgnoreCase(args[2])) throw new IllegalArgumentException("Wrong project");
            for (String address : Files.readAllLines(Paths.get(args[1]))) {
                Address a = currentProgram.getAddressFactory().getDefaultAddressSpace().getAddress(address);
                Function f = currentProgram.getFunctionManager().getFunctionAt(a);
                if (f == null) throw new IllegalArgumentException("Missing function " + address);
                hits.add(f);
            }
            recover(hits, Paths.get(args[3]));
            return;
        } else if (query.startsWith("0x") || query.startsWith("0X")) {
            Address a = currentProgram.getAddressFactory().getDefaultAddressSpace().getAddress(query.substring(2));
            Function f = currentProgram.getFunctionManager().getFunctionContaining(a);
            if (f != null) hits.add(f);
        } else {
            List<Function> partial = new ArrayList<>();
            String q = query.toLowerCase();
            for (Function f : currentProgram.getFunctionManager().getFunctions(true)) {
                if (f.isThunk() || f.isExternal()) continue;
                String n = f.getName(true);
                if (n.equals(query)) hits.add(f);
                else if (hits.isEmpty() && n.toLowerCase().contains(q)) {
                    if (partial.size() < 50) partial.add(f);
                    else more++;
                }
            }
            if (hits.isEmpty()) hits = partial;
            else more = 0;
        }
        StringBuilder out = new StringBuilder();
        boolean list = hits.size() > 3 && hits.stream().map(f -> f.getName(true)).distinct().count() > 1;
        DecompInterface d = null;
        if (!list && !hits.isEmpty()) {
            d = new DecompInterface();
            DecompileOptions o = new DecompileOptions();
            o.grabFromProgram(currentProgram);
            d.setOptions(o);
            d.toggleCCode(true);
            d.openProgram(currentProgram);
        }
        try {
            for (Function f : hits) {
                if (list) {
                    out.append(f.getEntryPoint()).append("  ").append(f.getName(true)).append("  ").append(f.getSignature().getPrototypeString()).append("\n");
                    continue;
                }
                DecompileResults r = d.decompileFunction(f, 120, monitor);
                String c = r.decompileCompleted() && r.getDecompiledFunction() != null ? r.getDecompiledFunction().getC() : "// not decompiled: " + r.getErrorMessage() + "\n";
                out.append("// ").append(f.getName(true)).append(" @ ").append(f.getEntryPoint()).append("\n// ").append(f.getSignature().getPrototypeString()).append("\n").append(c).append("\n");
            }
            if (list && more > 0) out.append("... ").append(more).append(" more; give more of the name\n");
        } finally {
            if (d != null) d.dispose();
        }
        Files.writeString(Paths.get(args[1]), out, StandardCharsets.UTF_8);
        println("decompile one: " + (hits.size() + more) + " matches for " + query);
    }
}
