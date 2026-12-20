// Recover field offsets erased from the C export. The translator only applies
// them when the original printed function and executable still match.
//@category OpenARK
import ghidra.app.decompiler.ClangFieldToken;
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.PrettyPrinter;
import ghidra.app.script.GhidraScript;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.HexFormat;

public class RecoverMemberOffsets extends GhidraScript {
    @Override
    public void run() throws Exception {
        var args = getScriptArgs();
        var build = currentProgram.getExecutableSHA256();
        if (!build.equalsIgnoreCase(args[2])) throw new IllegalArgumentException("Wrong project executable");
        var d = new DecompInterface();
        var options = new DecompileOptions();
        options.grabFromProgram(currentProgram);
        d.setOptions(options);
        d.toggleSyntaxTree(false);
        if (!d.openProgram(currentProgram)) throw new IllegalStateException(d.getLastMessage());
        var digest = MessageDigest.getInstance("SHA-256");
        int recovered = 0;
        try (var out = Files.newBufferedWriter(Path.of(args[1]))) {
            out.write(build + "\n");
            for (var va : Files.readAllLines(Path.of(args[0]))) {
                monitor.checkCancelled();
                var addr = currentProgram.getAddressFactory().getDefaultAddressSpace().getAddress(va);
                var f = currentProgram.getFunctionManager().getFunctionAt(addr);
                if (f == null) continue;
                var r = d.decompileFunction(f, 60, monitor);
                if (!r.decompileCompleted() || r.getCCodeMarkup() == null) continue;
                var printed = new StringBuilder();
                var offsets = new ArrayList<String>();
                for (var line : new PrettyPrinter(f, r.getCCodeMarkup(), null).getLines()) {
                    printed.append(line.getIndentString());
                    for (var token : line.getAllTokens()) {
                        if (token instanceof ClangFieldToken field && field.getText().equals("_padding_")
                                && field.getOffset() >= 0) {
                            offsets.add(printed.length() + ":" + field.getOffset());
                        }
                        printed.append(token.getText());
                    }
                    printed.append('\n');
                }
                String code = printed.toString().stripTrailing();
                if (offsets.isEmpty() || !code.equals(r.getDecompiledFunction().getC().replace("\r\n", "\n").stripTrailing())) continue;
                var hash = HexFormat.of().formatHex(digest.digest(code.getBytes(StandardCharsets.UTF_8)));
                out.write(va + "\t" + hash + "\t" + String.join(" ", offsets) + "\n");
                recovered++;
            }
        } finally {
            d.dispose();
        }
        println("Recovered member offsets in " + recovered + " functions");
    }
}
