{
  root,
  evaluatedCargoMarkdown ? null,
}:
let
  ciPath = ".github/workflows/ci.yml";
  flakePath = "flake.nix";
  ci = builtins.readFile (root + "/${ciPath}");
  flake = builtins.readFile (root + "/${flakePath}");
  dirDepthMax = 16;

  isCanonicalFile =
    rel:
    builtins.match "\\.?[A-Za-z0-9_-][A-Za-z0-9_.-]*(/\\.?[A-Za-z0-9_-][A-Za-z0-9_.-]*)*" rel != null;

  isMarkdown = rel: builtins.match ".*\\.md" rel != null;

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
      nonBlank = nonBlankLines found.raw;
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
      ) nonBlank;
      items = map (p: p.item) (builtins.filter (p: p.item != null) parsed);
    in
    {
      inherit items;
      errors =
        found.errors
        ++ map (p: p.error) (builtins.filter (p: p.error != null) parsed)
        ++ (if found.raw != null && nonBlank == [ ] then [ "${ciPath}: empty ${name} array" ] else [ ]);
    };

  walkMarkdownInDirs =
    startDirs:
    let
      step =
        state: _:
        if state.queue == [ ] then
          state
        else
          builtins.foldl'
            (
              acc: dir:
              let
                entries = builtins.readDir (root + "/${dir}");
                names = builtins.attrNames entries;
              in
              builtins.foldl' (
                inner: name:
                let
                  rel = "${dir}/${name}";
                  kind = entries.${name};
                in
                if kind == "directory" then
                  inner // { queue = inner.queue ++ [ rel ]; }
                else if kind == "regular" then
                  if isMarkdown rel then inner // { files = inner.files ++ [ rel ]; } else inner
                else if isMarkdown rel then
                  inner
                  // {
                    errors = inner.errors ++ [
                      "${flakePath}: cargoFiles directory contains non-regular Markdown entry ${rel}"
                    ];
                  }
                else
                  inner
              ) acc names
            )
            {
              queue = [ ];
              inherit (state) files errors;
            }
            state.queue;
      final = builtins.foldl' step {
        queue = startDirs;
        files = [ ];
        errors = [ ];
      } (builtins.genList (i: i) dirDepthMax);
    in
    {
      inherit (final) files;
      errors =
        final.errors
        ++ (
          if final.queue == [ ] then
            [ ]
          else
            [
              "${flakePath}: cargoFiles directory traversal exceeded depth limit ${toString dirDepthMax}"
            ]
        );
    };

  duplicatesOf =
    items:
    (builtins.foldl'
      (
        state: item:
        if builtins.elem item state.seen then
          {
            inherit (state) seen;
            duplicates =
              if builtins.elem item state.duplicates then state.duplicates else state.duplicates ++ [ item ];
          }
        else
          {
            seen = state.seen ++ [ item ];
            inherit (state) duplicates;
          }
      )
      {
        seen = [ ];
        duplicates = [ ];
      }
      items
    ).duplicates;

  extractCargoMarkdown =
    let
      found =
        extractUnique flakePath flake "\n[ ]*cargoFiles = pkgs\\.lib\\.fileset\\.unions \\[\n([^;]*)[ ]*];"
          "cargoFiles list";
      nonBlank = nonBlankLines found.raw;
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
      ) nonBlank;
      allItems = map (p: p.item) (builtins.filter (p: p.item != null) parsed);
      canonicalItems = builtins.filter isCanonicalFile allItems;
      itemEntries = map (item: {
        inherit item;
        kind = entryKind item;
      }) canonicalItems;
      badKindErrors = map (
        entry: "${flakePath}: cargoFiles entry ${entry.item} is not a regular file or directory"
      ) (builtins.filter (entry: entry.kind != "regular" && entry.kind != "directory") itemEntries);
      directMarkdown = map (entry: entry.item) (
        builtins.filter (entry: entry.kind == "regular" && isMarkdown entry.item) itemEntries
      );
      cargoDirs = map (entry: entry.item) (
        builtins.filter (entry: entry.kind == "directory") itemEntries
      );
      walked = walkMarkdownInDirs cargoDirs;
      items = directMarkdown ++ walked.files;
    in
    {
      inherit items;
      errors =
        found.errors
        ++ map (p: p.error) (builtins.filter (p: p.error != null) parsed)
        ++ (if found.raw != null && nonBlank == [ ] then [ "${flakePath}: empty cargoFiles list" ] else [ ])
        ++ map (file: "${flakePath}: cargoFiles entry ${file} is not a canonical relative path") (
          builtins.filter (file: !(isCanonicalFile file)) allItems
        )
        ++ badKindErrors
        ++ map (file: "${flakePath}: duplicate cargoFiles entry ${file}") (duplicatesOf allItems)
        ++ walked.errors;
    };

  validateMarkdownEntries =
    path: label: items:
    map (file: "${path}: ${label} entry ${file} is not a canonical relative path") (
      builtins.filter (file: !(isCanonicalFile file)) items
    )
    ++ map (file: "${path}: ${label} entry ${file} must end in .md") (
      builtins.filter (file: isCanonicalFile file && !(isMarkdown file)) items
    )
    ++ map (file: "${path}: ${label} entry ${file} is not a regular file") (
      builtins.filter (file: isCanonicalFile file && entryKind file != "regular") items
    )
    ++ map (file: "${path}: duplicate ${label} entry ${file}") (duplicatesOf items);

  codeMarkdown = extractArray "code_markdown";
  cargoMarkdown = extractCargoMarkdown;
  evaluatedErrors =
    if evaluatedCargoMarkdown == null then
      [ ]
    else if
      !(builtins.isList evaluatedCargoMarkdown)
      || !(builtins.all builtins.isString evaluatedCargoMarkdown)
    then
      [ "${flakePath}: evaluatedCargoMarkdown must be a list of relative path strings" ]
    else
      validateMarkdownEntries flakePath "evaluated cargoFiles" evaluatedCargoMarkdown
      ++ map (
        file:
        "${flakePath}: evaluated cargoFiles includes ${file}, which nix/code-markdown.nix missed when parsing cargoFiles"
      ) (builtins.filter (file: !(builtins.elem file cargoMarkdown.items)) evaluatedCargoMarkdown)
      ++ map (
        file: "${flakePath}: nix/code-markdown.nix parsed ${file}, which is not in evaluated cargoFiles"
      ) (builtins.filter (file: !(builtins.elem file evaluatedCargoMarkdown)) cargoMarkdown.items);
in
codeMarkdown.errors
++ cargoMarkdown.errors
++ validateMarkdownEntries ciPath "code_markdown" codeMarkdown.items
++ validateMarkdownEntries flakePath "cargoFiles markdown" cargoMarkdown.items
++ evaluatedErrors
++ map (file: "${ciPath}: code_markdown is missing ${file} from ${flakePath} cargoFiles") (
  builtins.filter (file: !(builtins.elem file codeMarkdown.items)) cargoMarkdown.items
)
++ map (file: "${ciPath}: code_markdown has ${file} not in ${flakePath} cargoFiles") (
  builtins.filter (
    file: isCanonicalFile file && isMarkdown file && !(builtins.elem file cargoMarkdown.items)
  ) codeMarkdown.items
)
