{ root }:
let
  ciPath = ".github/workflows/ci.yml";
  flakePath = "flake.nix";
  ci = builtins.readFile (root + "/${ciPath}");
  flake = builtins.readFile (root + "/${flakePath}");

  isCanonicalFile =
    rel:
    builtins.match "\\.?[A-Za-z0-9_-][A-Za-z0-9_.-]*(/\\.?[A-Za-z0-9_-][A-Za-z0-9_.-]*)*" rel != null;

  entryKind =
    rel:
    let
      parent = dirOf rel;
      base = baseNameOf rel;
      dir = if parent == "." then root else root + "/${parent}";
    in
    if builtins.pathExists (root + "/${rel}") then (builtins.readDir dir).${base} or null else null;

  extractUnique =
    path: text: pattern: label:
    let
      matches = builtins.filter builtins.isList (builtins.split pattern text);
    in
    if matches == [ ] then
      {
        raw = null;
        errors = [ "${path}: missing ${label}" ];
      }
    else if builtins.length matches > 1 then
      {
        raw = null;
        errors = [ "${path}: multiple ${label} blocks found" ];
      }
    else
      {
        raw = builtins.head (builtins.head matches);
        errors = [ ];
      };

  nonBlankLines =
    raw:
    if raw == null then
      [ ]
    else
      builtins.filter (line: builtins.match "[ \t\r]*" line == null) (
        builtins.filter builtins.isString (builtins.split "\n" raw)
      );

  extractArray =
    name:
    let
      found = extractUnique ciPath ci "\n[ ]*${name}=\\(\n([^)]*)\\)" "${name} array";
      parsed = map (
        line:
        let
          m = builtins.match "[ \t]*([^ \t\r]+)[ \t\r]*" line;
        in
        if m == null then
          {
            item = null;
            error = "${ciPath}: ${name} line must hold one path: ${line}";
          }
        else
          {
            item = builtins.head m;
            error = null;
          }
      ) (nonBlankLines found.raw);
      items = map (p: p.item) (builtins.filter (p: p.item != null) parsed);
    in
    {
      inherit items;
      errors =
        found.errors
        ++ map (p: p.error) (builtins.filter (p: p.error != null) parsed)
        ++ (if found.raw != null && items == [ ] then [ "${ciPath}: empty ${name} array" ] else [ ]);
    };

  extractCargoMarkdown =
    let
      found =
        extractUnique flakePath flake "\n[ ]*cargoFiles = pkgs\\.lib\\.fileset\\.unions \\[\n([^;]*)[ ]*];"
          "cargoFiles list";
      parsed = map (
        line:
        let
          m = builtins.match "[ \t]*\\./([^ \t\r]+)[ \t\r]*" line;
        in
        if m == null then
          {
            item = null;
            error = "${flakePath}: cargoFiles line must hold one ./path: ${line}";
          }
        else
          {
            item = builtins.head m;
            error = null;
          }
      ) (nonBlankLines found.raw);
      allItems = map (p: p.item) (builtins.filter (p: p.item != null) parsed);
      items = builtins.filter (item: builtins.match ".*\\.md" item != null) allItems;
    in
    {
      inherit items;
      errors = found.errors ++ map (p: p.error) (builtins.filter (p: p.error != null) parsed);
    };

  duplicatesOf =
    items:
    (builtins.foldl'
      (
        state: item:
        if builtins.elem item state.seen then
          {
            inherit (state) seen;
            dups = if builtins.elem item state.dups then state.dups else state.dups ++ [ item ];
          }
        else
          {
            seen = state.seen ++ [ item ];
            inherit (state) dups;
          }
      )
      {
        seen = [ ];
        dups = [ ];
      }
      items
    ).dups;

  validateFileEntries =
    path: label: items:
    map (file: "${path}: ${label} entry ${file} is not a canonical relative path") (
      builtins.filter (file: !(isCanonicalFile file)) items
    )
    ++ map (file: "${path}: ${label} entry ${file} is not a regular file") (
      builtins.filter (file: isCanonicalFile file && entryKind file != "regular") items
    )
    ++ map (file: "${path}: duplicate ${label} entry ${file}") (duplicatesOf items);

  codeMarkdown = extractArray "code_markdown";
  cargoMarkdown = extractCargoMarkdown;
in
codeMarkdown.errors
++ cargoMarkdown.errors
++ validateFileEntries ciPath "code_markdown" codeMarkdown.items
++ validateFileEntries flakePath "cargoFiles" cargoMarkdown.items
++ map (file: "${ciPath}: code_markdown is missing ${file} from ${flakePath} cargoFiles") (
  builtins.filter (file: !(builtins.elem file codeMarkdown.items)) cargoMarkdown.items
)
++ map (file: "${ciPath}: code_markdown has ${file} not in ${flakePath} cargoFiles") (
  builtins.filter (file: !(builtins.elem file cargoMarkdown.items)) codeMarkdown.items
)
