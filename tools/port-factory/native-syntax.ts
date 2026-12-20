// Parse Ghidra's structured C syntax, keeping expression and statement order.
export type Expr =
  | {kind:"atom"; text:string}
  | {kind:"call"; name:string; args:Expr[]}
  | {kind:"indirect"; callee:Expr; args:Expr[]}
  | {kind:"cast"; type:string; value:Expr}
  | {kind:"member"; op:string; base:Expr; name:string}
  | {kind:"subscript"; base:Expr; index:Expr}
  | {kind:"unary"; op:string; value:Expr}
  | {kind:"binary"; op:string; left:Expr; right:Expr}
  | {kind:"choose"; condition:Expr; yes:Expr; no:Expr};

export class Untranslated extends Error {}

const identifier=/^[A-Za-z_]\w*$/;
const operatorName=new Set(["==","!=","<=",">=","+","-","*","/","%","=","<<",">>","&","|","^","~","!"]);
export const nativeLabel=/^LAB_[a-f0-9]+$/i;
const integerSuffix=String.raw`(?:[uU](?:ll|LL|[lL])?|(?:ll|LL|[lL])[uU]?)`;
export const nativeInteger=new RegExp(String.raw`^(0[xX][\da-fA-F]+|\d+)(`+integerSuffix+`)?$`);
const token=new RegExp([
  String.raw`\s+|\/\/[^\n]*|0[xX][\da-fA-F]+`+integerSuffix+"?",
  String.raw`(?:\d+\.\d*|\.\d+)(?:[eE][+-]?\d+)?[fF]?|\d+[eE][+-]?\d+[fF]?|\d+`+integerSuffix+"?",
  String.raw`'(?:[^'\\\n]|\\(?:[0-7]{1,3}|x[\da-fA-F]{1,2}|.))'|[A-Za-z_]\w*|<<=|>>=|::|->|\+\+|--|&&|\|\||<<|>>|[=<>!+*/%&|^\-]=|[(){}\[\];:,.?=<>!~+*/%&|^\-]`,
].join("|"),"gy");

const precedence=new Map([
  [",",1],["=",2],["+=",2],["-=",2],["*=",2],["&=",2],["|=",2],["^=",2],
  ["?",3],["||",4],["&&",5],["|",6],["^",7],["&",8],["==",9],["!=",9],
  ["<",10],["<=",10],[">",10],[">=",10],["<<",11],[">>",11],["+",12],["-",12],
  ["*",13],["/",13],["%",13],
]);

export class NativeSyntax {
  private tokens:string[]=[];
  at=0;

  constructor(body:string,private readonly templateTarget:(name:string)=>boolean=()=>false) {
    token.lastIndex=0;
    while (token.lastIndex<body.length) {
      const pos=token.lastIndex;
      const match=token.exec(body);
      if (!match) throw new Untranslated("unsupported token at source line "+(body.slice(0,pos).split("\n").length));
      if (!/^\s|^\/\//.test(match[0])) this.tokens.push(match[0]);
    }
  }
  peek(ahead=0) { return this.tokens[this.at+ahead]??""; }
  take(want:string) {
    if (this.peek()!==want) return false;
    this.at++;
    return true;
  }
  need(want:string) {
    if (!this.take(want)) throw new Untranslated("expected "+want+" before "+(this.peek()||"end of body"));
  }
  name() {
    if (!identifier.test(this.peek())) throw new Untranslated("expected identifier");
    return this.tokens[this.at++];
  }
  private callableName() {
    const name=this.name();
    return name==="operator" && operatorName.has(this.peek())?name+this.tokens[this.at++]:name;
  }
  forwardLabels() {
    let depth=0;
    const found:string[]=[];
    for (let i=this.at;i<this.tokens.length;i++) {
      const current=this.tokens[i];
      if (current==="{") depth++;
      else if (current==="}") {
        if (!depth) break;
        depth--;
      } else if (!depth && nativeLabel.test(current) && this.tokens[i+1]===":") {
        found.push(current);
      }
    }
    return found;
  }
  hasBackwardJump(label:string) {
    let depth=0, defined=false;
    for (let i=this.at;i<this.tokens.length;i++) {
      const t=this.tokens[i];
      if (t==="{") depth++;
      if (t==="}" && depth--===0) break;
      if (!depth && t===label && this.tokens[i+1]===":") defined=true;
      if (defined && t==="goto" && this.tokens[i+1]===label) return true;
    }
    return false;
  }
  siblingEntry() {
    const tokens=this.tokens;
    // Restrict this to two braced arms and a label at the start of one
    // arm. Entering after earlier statements or declarations needs a CFG.
    const armEnd=(start:number)=>{
      if (tokens[start]!=="{") return;
      let depth=0;
      for (let i=start;i<tokens.length;i++) {
        if (tokens[i]==="{") depth++;
        if (tokens[i]==="}" && --depth===0) return i;
      }
    };
    const yes=this.at, yesEnd=armEnd(yes);
    if (yesEnd===undefined || tokens[yesEnd+1]!=="else") return;
    const no=yesEnd+2, noEnd=armEnd(no);
    if (noEnd===undefined) return;
    const labelAt=(start:number)=>nativeLabel.test(tokens[start+1]??"") && tokens[start+2]===":"?tokens[start+1]:undefined;
    const yesLabel=labelAt(yes), noLabel=labelAt(no);
    if (Boolean(yesLabel)===Boolean(noLabel)) return;
    const label=yesLabel??noLabel!;
    const other=yesLabel?no:yes, otherEnd=yesLabel?noEnd:yesEnd;
    if (!tokens.slice(other+1,otherEnd).some((t,i)=>t==="goto" && tokens[other+2+i]===label)) return;
    if (tokens.filter((t,i)=>t===label && tokens[i+1]===":").length!==1) return;
    return {label,other,entry:(yesLabel?yes:no)+3,entryOnTrue:!!yesLabel,after:noEnd+1};
  }
  private template() {
    if (this.peek()!=="<") return "";
    // The lexer keeps >> intact for shifts. In a template type it closes
    // two levels. Roll back if the opening < belongs to an expression.
    const start=this.at;
    let depth=0;
    do {
      const part=this.peek();
      if (!/^(?:\w+|::|[<>,*]|>>)$/.test(part)) break;
      if (part==="<") depth++;
      if (part===">" || part===">>") depth-=part.length;
      this.at++;
    } while (depth>0);
    if (depth===0) return this.tokens.slice(start,this.at).join("");
    this.at=start;
    return "";
  }
  type() {
    if (!identifier.test(this.peek())) return;
    let type=this.name()+this.template();
    while (this.take("::")) type+="::"+this.name()+this.template();
    while (this.take("*")) type+=" *";
    return type;
  }
  expression(min=1):Expr {
    let left=this.prefix();
    for (;;) {
      const op=this.peek(), rank=precedence.get(op)??0;
      if (rank<min) return left;
      this.at++;
      if (op==="?") {
        const yes=this.expression();
        this.need(":");
        left={kind:"choose",condition:left,yes,no:this.expression(rank)};
      } else {
        left={kind:"binary",op,left,right:this.expression(rank===2?rank:rank+1)};
      }
    }
  }
  private arguments() {
    const args:Expr[]=[];
    if (this.peek()!==")") {
      do { args.push(this.expression(2)); } while (this.take(","));
    }
    this.need(")");
    return args;
  }
  private prefix():Expr {
    const op=this.peek();
    if (["!","~","+","-","&","*","++","--"].includes(op)) {
      this.at++;
      return {kind:"unary",op,value:this.prefix()};
    }
    let value:Expr;
    if (this.take("(")) {
      const start=this.at;
      const type=this.type();
      if (type && this.take(")") && (nativeScalar(type) || type.endsWith(" *"))) {
        return {kind:"cast",type,value:this.prefix()};
      }
      this.at=start;
      value=this.expression();
      this.need(")");
    } else if (identifier.test(this.peek())) {
      let text=this.callableName();
      for (;;) {
        const start=this.at, before=text;
        text+=this.template();
        if (this.take("::")) {
          text+="::"+this.callableName();
          continue;
        }
        // Comparisons can also look like angle brackets followed by a
        // parenthesis. Commit a terminal template only for an indexed call.
        if (this.peek()!=="(" || !this.templateTarget(text)) {
          this.at=start;
          text=before;
        }
        break;
      }
      if (this.take("(")) {
        value={kind:"call",name:text,args:this.arguments()};
      } else value={kind:"atom",text};
    } else {
      if (!/^[.\d']/.test(this.peek())) throw new Untranslated("unsupported expression before "+(this.peek()||"end of body"));
      value={kind:"atom",text:this.tokens[this.at++]};
    }
    for (;;) {
      const next=this.peek();
      if (next==="." || next==="->") {
        this.at++;
        value={kind:"member",op:next,base:value,name:this.name()};
      } else if (this.take("[")) {
        const index=this.expression();
        this.need("]");
        value={kind:"subscript",base:value,index};
      } else if (this.take("(")) {
        value={kind:"indirect",callee:value,args:this.arguments()};
      } else if (next==="++" || next==="--") {
        this.at++;
        return {kind:"unary",op:"post"+next,value};
      } else return value;
    }
  }
}

const nativeScalars=new Map(Object.entries({
  bool:"bool", char:"i8", byte:"u8", uchar:"u8", ushort:"u16", short:"i16",
  int:"i32", uint:"u32", long:"i32", ulong:"u32", long64:"i64", ulong64:"u64", wchar_t:"u16",
  longlong:"i64", ulonglong:"u64", float:"f32", double:"f64", void:"()",
  undefined1:"u8", undefined2:"u16", undefined4:"u32", undefined8:"u64",
}));
export const nativeScalar=(name:string)=>nativeScalars.get(name);
