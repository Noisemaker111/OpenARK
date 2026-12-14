// Decompiles the functions matching one name (or address) from the kept, already analyzed Ghidra
// project (`openark decompile fn`): no analysis, so seconds instead of the hours the whole exe takes.
// Writes `<out>`: for each match `// <name> @ <address>`, `// <signature>`, then its C, the same shape
// as ExportDecompiled.java's files. A name matches exactly (every overload), else by case-insensitive
// substring (at most 50, listed without C). Run: analyzeHeadless <project dir> job -process <exe>
// -noanalysis -readOnly -scriptPath tools/decompile -postScript DecompileOne.java <name|0xaddr> <out>
//@category OpenARK
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;

public class DecompileOne extends GhidraScript {
    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        String query = args[0];
        List<Function> hits = new ArrayList<>();
        if (query.startsWith("0x")) {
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
                else if (hits.isEmpty() && partial.size() <= 50 && n.toLowerCase().contains(q)) partial.add(f);
            }
            if (hits.isEmpty()) hits = partial;
        }
        StringBuilder out = new StringBuilder();
        boolean list = hits.size() > 3 && hits.stream().map(f -> f.getName(true)).distinct().count() > 1;
        DecompInterface d = new DecompInterface();
        if (!list) {
            DecompileOptions o = new DecompileOptions();
            o.grabFromProgram(currentProgram);
            d.setOptions(o);
            d.toggleCCode(true);
            d.openProgram(currentProgram);
        }
        for (Function f : hits) {
            if (list) {
                out.append(f.getEntryPoint()).append("  ").append(f.getName(true)).append("  ").append(f.getSignature().getPrototypeString()).append("\n");
                continue;
            }
            DecompileResults r = d.decompileFunction(f, 120, monitor);
            String c = r.decompileCompleted() && r.getDecompiledFunction() != null ? r.getDecompiledFunction().getC() : "// not decompiled: " + r.getErrorMessage() + "\n";
            out.append("// ").append(f.getName(true)).append(" @ ").append(f.getEntryPoint()).append("\n// ").append(f.getSignature().getPrototypeString()).append("\n").append(c).append("\n");
        }
        d.dispose();
        Files.writeString(Paths.get(args[1]), out, StandardCharsets.UTF_8);
        println("decompile one: " + hits.size() + " matches for " + query);
    }
}
