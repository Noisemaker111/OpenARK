// Decompiles every simul:: function of the program into one file (args[0]).
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.decompiler.parallel.DecompilerCallback;
import ghidra.app.decompiler.parallel.ParallelDecompiler;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.listing.Function;
import ghidra.util.task.TaskMonitor;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;

public class DumpSimul extends GhidraScript {
    @Override
    public void run() throws Exception {
        List<Function> hits = new ArrayList<>();
        for (Function f : currentProgram.getFunctionManager().getFunctions(true)) {
            if (f.isThunk() || f.isExternal()) continue;
            String n = f.getName(true);
            if (n.startsWith("simul::") && !n.contains("Templ_") && !n.startsWith("simul::base::")) hits.add(f);
        }
        println("dumping " + hits.size());
        var cb = new DecompilerCallback<String>(currentProgram, d -> {
            DecompileOptions o = new DecompileOptions();
            o.grabFromProgram(currentProgram);
            d.setOptions(o);
            d.toggleCCode(true);
            d.toggleSyntaxTree(false);
        }) {
            @Override
            public String process(DecompileResults r, TaskMonitor m) {
                Function f = r.getFunction();
                String body = r.decompileCompleted() && r.getDecompiledFunction() != null
                    ? r.getDecompiledFunction().getC() : "// failed\n";
                return "//@@ " + f.getName(true) + " @ " + f.getEntryPoint() + "\n// "
                    + f.getSignature().getPrototypeString() + "\n" + body + "\n";
            }
        };
        cb.setTimeout(60);
        try {
            var results = ParallelDecompiler.decompileFunctions(cb, hits, monitor);
            java.util.Collections.sort(results);
            Files.writeString(Paths.get(getScriptArgs()[0]), String.join("", results), StandardCharsets.UTF_8);
        } finally {
            cb.dispose();
        }
    }
}
