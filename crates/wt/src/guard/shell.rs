//! A small reader for the shell forms agents write. It never runs anything and is
//! linear in the input. It understands quoting, separators, subshells, command substitution,
//! redirections and here-documents well enough to find the simple commands in a line and the
//! words of each.

/// One piece of a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Literal text (quotes and escapes already removed).
    Lit(String),
    /// `$NAME` or `${NAME}`.
    Var(String),
    /// An unquoted `~` at the start of a word.
    Home,
    /// Something whose value cannot be known here: `$1`, `${x:-y}`, `$((1+2))`, an array.
    Unknown,
    /// `$(...)`, backticks or a process substitution: the commands inside.
    Subst(Vec<Item>),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Word {
    pub parts: Vec<Part>,
    /// Some part of the word was quoted or escaped.
    pub quoted: bool,
}

impl Word {
    pub fn lit(s: &str) -> Word {
        Word {
            parts: vec![Part::Lit(s.to_string())],
            quoted: false,
        }
    }
}

/// How a command is joined to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conn {
    /// `;`, a newline, or the start.
    Seq,
    /// `&&`
    And,
    /// The double pipe.
    Or,
    /// A pipe.
    Pipe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Simple {
        words: Vec<Word>,
        /// Redirection targets. Kept because they can hold command substitutions.
        redirs: Vec<Word>,
    },
    /// `( ... )`
    Sub(Vec<Item>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub conn: Conn,
    /// The list this command belongs to ends with `&`.
    pub background: bool,
    /// The command is on either side of a pipe.
    pub piped: bool,
    pub node: Node,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseError(pub &'static str);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Term {
    Eof,
    Paren,
    Backtick,
}

const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
    /// Here-documents announced on the current line: (delimiter, strip leading tabs).
    heredocs: Vec<(Vec<u8>, bool)>,
}

/// Parse a command line into its commands.
pub fn parse(src: &str) -> Result<Vec<Item>, ParseError> {
    let mut p = Parser {
        s: src.as_bytes(),
        i: 0,
        depth: 0,
        heredocs: Vec::new(),
    };
    p.list(Term::Eof)
}

fn flush(parts: &mut Vec<Part>, lit: &mut Vec<u8>) {
    if !lit.is_empty() {
        parts.push(Part::Lit(String::from_utf8_lossy(lit).into_owned()));
        lit.clear();
    }
}

fn is_name_start(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphabetic()
}

fn is_name(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphanumeric()
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn peek_at(&self, n: usize) -> Option<u8> {
        self.s.get(self.i + n).copied()
    }

    fn starts_with(&self, t: &[u8]) -> bool {
        self.s[self.i..].starts_with(t)
    }

    /// Skip spaces, tabs, line continuations and a comment (up to, not including, the newline).
    fn blanks(&mut self) {
        loop {
            match self.peek() {
                Some(b' ') | Some(b'\t') | Some(b'\r') => self.i += 1,
                Some(b'\\') if self.peek_at(1) == Some(b'\n') => self.i += 2,
                Some(b'#') => {
                    while let Some(c) = self.peek() {
                        if c == b'\n' {
                            break;
                        }
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
    }

    /// After a newline: skip the bodies of the here-documents announced on that line.
    fn skip_heredocs(&mut self) {
        let docs = std::mem::take(&mut self.heredocs);
        for (delim, strip) in docs {
            loop {
                if self.i >= self.s.len() {
                    return;
                }
                let end = self.s[self.i..]
                    .iter()
                    .position(|b| *b == b'\n')
                    .map(|n| self.i + n)
                    .unwrap_or(self.s.len());
                let mut line = &self.s[self.i..end];
                if strip {
                    while line.first() == Some(&b'\t') {
                        line = &line[1..];
                    }
                }
                if line.last() == Some(&b'\r') {
                    line = &line[..line.len() - 1];
                }
                let done = line == delim.as_slice();
                self.i = (end + 1).min(self.s.len());
                if done {
                    break;
                }
            }
        }
    }

    /// `((` arithmetic: skip to the matching `))`. False (and nothing consumed) when the text is
    /// not shaped like that, in which case the caller reads it as nested subshells.
    fn skip_arith(&mut self) -> bool {
        let mut depth = 0usize;
        let mut j = self.i;
        while j < self.s.len() {
            match self.s[j] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        if j > 0 && self.s[j - 1] == b')' {
                            self.i = j + 1;
                            return true;
                        }
                        return false;
                    }
                }
                b'\n' | b';' => return false,
                _ => {}
            }
            j += 1;
        }
        false
    }

    /// Skip a balanced `( ... )` that is part of a word (an array assignment).
    fn skip_parens(&mut self) -> Result<(), ParseError> {
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                b'\\' => self.i += 1,
                _ => {}
            }
        }
        Err(ParseError("unterminated ( in a word"))
    }

    fn list(&mut self, term: Term) -> Result<Vec<Item>, ParseError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ParseError("nesting too deep"));
        }
        let mut items: Vec<Item> = Vec::new();
        let mut conn = Conn::Seq;
        let mut list_start = 0usize;
        loop {
            self.blanks();
            let Some(c) = self.peek() else {
                if term == Term::Eof {
                    break;
                }
                return Err(ParseError(if term == Term::Paren {
                    "unterminated ("
                } else {
                    "unterminated backtick"
                }));
            };
            match c {
                b'\n' => {
                    self.i += 1;
                    self.skip_heredocs();
                    conn = Conn::Seq;
                    list_start = items.len();
                }
                b';' => {
                    self.i += 1;
                    while matches!(self.peek(), Some(b';') | Some(b'&')) {
                        self.i += 1; // ;; and ;& of a case statement
                    }
                    conn = Conn::Seq;
                    list_start = items.len();
                }
                b'&' if self.peek_at(1) == Some(b'&') => {
                    self.i += 2;
                    conn = Conn::And;
                }
                b'&' if self.peek_at(1) != Some(b'>') => {
                    self.i += 1;
                    for it in &mut items[list_start..] {
                        it.background = true;
                    }
                    conn = Conn::Seq;
                    list_start = items.len();
                }
                b'|' => {
                    if self.peek_at(1) == Some(b'|') {
                        self.i += 2;
                        conn = Conn::Or;
                    } else {
                        self.i += 1;
                        if self.peek() == Some(b'&') {
                            self.i += 1;
                        }
                        conn = Conn::Pipe;
                        if let Some(last) = items.last_mut() {
                            last.piped = true;
                        }
                    }
                }
                b')' => {
                    self.i += 1;
                    if term == Term::Paren {
                        self.depth -= 1;
                        return Ok(items);
                    }
                    // A stray `)`: the end of a case pattern. Whatever follows is a command.
                    conn = Conn::Seq;
                    list_start = items.len();
                }
                b'`' if term == Term::Backtick => {
                    self.i += 1;
                    self.depth -= 1;
                    return Ok(items);
                }
                b'(' => {
                    if self.peek_at(1) == Some(b'(') && self.skip_arith() {
                        continue;
                    }
                    self.i += 1;
                    let inner = self.list(Term::Paren)?;
                    items.push(Item {
                        conn,
                        background: false,
                        piped: conn == Conn::Pipe,
                        node: Node::Sub(inner),
                    });
                    conn = Conn::Seq;
                }
                _ => {
                    let before = self.i;
                    let (words, redirs) = self.simple(term)?;
                    if !words.is_empty() || !redirs.is_empty() {
                        items.push(Item {
                            conn,
                            background: false,
                            piped: conn == Conn::Pipe,
                            node: Node::Simple { words, redirs },
                        });
                        conn = Conn::Seq;
                    }
                    if self.i == before {
                        // Nothing was consumed: step over the byte so the loop always ends.
                        self.i += 1;
                    }
                }
            }
        }
        self.depth -= 1;
        Ok(items)
    }

    fn simple(&mut self, term: Term) -> Result<(Vec<Word>, Vec<Word>), ParseError> {
        let mut words = Vec::new();
        let mut redirs = Vec::new();
        loop {
            self.blanks();
            let Some(c) = self.peek() else {
                break;
            };
            match c {
                b'\n' | b';' | b'|' | b')' | b'(' => break,
                b'&' => {
                    if self.peek_at(1) == Some(b'>') {
                        self.i += 2;
                        if self.peek() == Some(b'>') {
                            self.i += 1;
                        }
                        self.blanks();
                        let w = self.word(term)?;
                        redirs.push(w);
                    } else {
                        break;
                    }
                }
                b'`' if term == Term::Backtick => break,
                b'<' | b'>' => self.redirect(&mut redirs, term)?,
                _ => {
                    if c.is_ascii_digit() {
                        let mut j = self.i;
                        while j < self.s.len() && self.s[j].is_ascii_digit() {
                            j += 1;
                        }
                        if j < self.s.len() && (self.s[j] == b'<' || self.s[j] == b'>') {
                            self.i = j;
                            self.redirect(&mut redirs, term)?;
                            continue;
                        }
                    }
                    let before = self.i;
                    let w = self.word(term)?;
                    if self.i == before {
                        break;
                    }
                    words.push(w);
                }
            }
        }
        Ok((words, redirs))
    }

    fn redirect(&mut self, redirs: &mut Vec<Word>, term: Term) -> Result<(), ParseError> {
        // Process substitution: <(cmd) and >(cmd).
        if self.peek_at(1) == Some(b'(') {
            self.i += 2;
            let inner = self.list(Term::Paren)?;
            redirs.push(Word {
                parts: vec![Part::Subst(inner)],
                quoted: false,
            });
            return Ok(());
        }
        if self.starts_with(b"<<<") {
            self.i += 3;
        } else if self.starts_with(b"<<") {
            self.i += 2;
            let strip = self.peek() == Some(b'-');
            if strip {
                self.i += 1;
            }
            self.blanks();
            let w = self.word(term)?;
            let mut delim = Vec::new();
            for p in &w.parts {
                if let Part::Lit(s) = p {
                    delim.extend_from_slice(s.as_bytes());
                }
            }
            self.heredocs.push((delim, strip));
            return Ok(());
        } else {
            self.i += 1;
            if matches!(self.peek(), Some(b'>') | Some(b'&') | Some(b'|')) {
                self.i += 1;
            }
        }
        self.blanks();
        if matches!(
            self.peek(),
            None | Some(b'\n') | Some(b';') | Some(b'|') | Some(b'&') | Some(b')') | Some(b'(')
        ) {
            return Ok(());
        }
        let w = self.word(term)?;
        redirs.push(w);
        Ok(())
    }

    fn word(&mut self, term: Term) -> Result<Word, ParseError> {
        let mut parts: Vec<Part> = Vec::new();
        let mut lit: Vec<u8> = Vec::new();
        let mut quoted = false;
        let start = self.i;
        while let Some(c) = self.peek() {
            match c {
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b')' | b'<' | b'>' => break,
                b'(' => {
                    if lit.last() == Some(&b'=') {
                        self.skip_parens()?;
                        flush(&mut parts, &mut lit);
                        parts.push(Part::Unknown);
                    } else {
                        break;
                    }
                }
                b'`' => {
                    if term == Term::Backtick {
                        break;
                    }
                    self.i += 1;
                    flush(&mut parts, &mut lit);
                    let inner = self.list(Term::Backtick)?;
                    parts.push(Part::Subst(inner));
                }
                b'\\' => {
                    self.i += 1;
                    match self.peek() {
                        Some(b'\n') => self.i += 1,
                        Some(ch) => {
                            lit.push(ch);
                            self.i += 1;
                            quoted = true;
                        }
                        None => {}
                    }
                }
                b'\'' => {
                    self.i += 1;
                    quoted = true;
                    loop {
                        match self.peek() {
                            Some(b'\'') => {
                                self.i += 1;
                                break;
                            }
                            Some(ch) => {
                                lit.push(ch);
                                self.i += 1;
                            }
                            None => return Err(ParseError("unterminated single quote")),
                        }
                    }
                }
                b'"' => {
                    self.i += 1;
                    quoted = true;
                    self.dquote(&mut parts, &mut lit)?;
                }
                b'$' => self.dollar(&mut parts, &mut lit, false)?,
                b'~' if self.i == start
                    && matches!(
                        self.peek_at(1),
                        None | Some(b'/')
                            | Some(b' ')
                            | Some(b'\t')
                            | Some(b'\n')
                            | Some(b';')
                            | Some(b'&')
                            | Some(b'|')
                            | Some(b')')
                    ) =>
                {
                    self.i += 1;
                    parts.push(Part::Home);
                }
                _ => {
                    lit.push(c);
                    self.i += 1;
                }
            }
        }
        flush(&mut parts, &mut lit);
        Ok(Word { parts, quoted })
    }

    fn dquote(&mut self, parts: &mut Vec<Part>, lit: &mut Vec<u8>) -> Result<(), ParseError> {
        loop {
            let Some(c) = self.peek() else {
                return Err(ParseError("unterminated double quote"));
            };
            match c {
                b'"' => {
                    self.i += 1;
                    return Ok(());
                }
                b'\\' => {
                    self.i += 1;
                    match self.peek() {
                        Some(ch @ (b'$' | b'`' | b'"' | b'\\')) => {
                            lit.push(ch);
                            self.i += 1;
                        }
                        Some(b'\n') => self.i += 1,
                        _ => lit.push(b'\\'),
                    }
                }
                b'$' => self.dollar(parts, lit, true)?,
                b'`' => {
                    self.i += 1;
                    flush(parts, lit);
                    let inner = self.list(Term::Backtick)?;
                    parts.push(Part::Subst(inner));
                }
                _ => {
                    lit.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// At a `$`.
    fn dollar(
        &mut self,
        parts: &mut Vec<Part>,
        lit: &mut Vec<u8>,
        in_dquote: bool,
    ) -> Result<(), ParseError> {
        self.i += 1;
        match self.peek() {
            Some(b'(') => {
                flush(parts, lit);
                if self.peek_at(1) == Some(b'(') && self.skip_arith() {
                    parts.push(Part::Unknown);
                } else {
                    self.i += 1;
                    let inner = self.list(Term::Paren)?;
                    parts.push(Part::Subst(inner));
                }
            }
            Some(b'{') => {
                self.i += 1;
                let begin = self.i;
                let mut depth = 1usize;
                loop {
                    match self.peek() {
                        Some(b'{') => depth += 1,
                        Some(b'}') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        Some(b'\\') => self.i += 1,
                        Some(_) => {}
                        None => return Err(ParseError("unterminated ${")),
                    }
                    self.i += 1;
                }
                let inner = &self.s[begin..self.i.min(self.s.len())];
                self.i += 1;
                flush(parts, lit);
                if !inner.is_empty() && is_name_start(inner[0]) && inner.iter().all(|c| is_name(*c))
                {
                    parts.push(Part::Var(String::from_utf8_lossy(inner).into_owned()));
                } else {
                    parts.push(Part::Unknown);
                }
            }
            Some(b'\'') if !in_dquote => {
                // $'...' ANSI-C quoting
                self.i += 1;
                loop {
                    match self.peek() {
                        Some(b'\'') => {
                            self.i += 1;
                            break;
                        }
                        Some(b'\\') => {
                            self.i += 1;
                            match self.peek() {
                                Some(b'n') => lit.push(b'\n'),
                                Some(b't') => lit.push(b'\t'),
                                Some(ch) => lit.push(ch),
                                None => return Err(ParseError("unterminated $' quote")),
                            }
                            self.i += 1;
                        }
                        Some(ch) => {
                            lit.push(ch);
                            self.i += 1;
                        }
                        None => return Err(ParseError("unterminated $' quote")),
                    }
                }
            }
            Some(b'"') if !in_dquote => {} // $"..." reads as a normal double-quoted string
            Some(c) if is_name_start(c) => {
                let begin = self.i;
                while self.peek().map(is_name).unwrap_or(false) {
                    self.i += 1;
                }
                flush(parts, lit);
                parts.push(Part::Var(
                    String::from_utf8_lossy(&self.s[begin..self.i]).into_owned(),
                ));
            }
            Some(c) if c.is_ascii_digit() || b"?$!#@*-".contains(&c) => {
                self.i += 1;
                flush(parts, lit);
                parts.push(Part::Unknown);
            }
            _ => lit.push(b'$'),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Render the commands back as text: words joined by spaces inside `[...]`, with the joiner
    /// in front, `(...)` for subshells and `$<...>` for substitutions.
    fn show(items: &[Item]) -> String {
        items
            .iter()
            .map(|it| {
                let conn = match it.conn {
                    Conn::Seq => "",
                    Conn::And => "&& ",
                    Conn::Or => "|| ",
                    Conn::Pipe => "| ",
                };
                let bg = if it.background { " &" } else { "" };
                let body = match &it.node {
                    Node::Simple { words, .. } => format!(
                        "[{}]",
                        words.iter().map(show_word).collect::<Vec<_>>().join(" ")
                    ),
                    Node::Sub(inner) => format!("({})", show(inner)),
                };
                format!("{conn}{body}{bg}")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn show_word(w: &Word) -> String {
        w.parts
            .iter()
            .map(|p| match p {
                Part::Lit(s) => s.clone(),
                Part::Var(n) => format!("${{{n}}}"),
                Part::Home => "~".to_string(),
                Part::Unknown => "<?>".to_string(),
                Part::Subst(inner) => format!("$<{}>", show(inner)),
            })
            .collect()
    }

    fn p(src: &str) -> String {
        show(&parse(src).unwrap_or_else(|e| panic!("{src:?}: {}", e.0)))
    }

    #[test]
    fn separators() {
        assert_eq!(p("a b; c && d || e | f"), "[a b] [c] && [d] || [e] | [f]");
        assert_eq!(p("a\nb\n\nc"), "[a] [b] [c]");
        assert_eq!(p("a & b"), "[a] & [b]");
        assert_eq!(p("a && b & c"), "[a] & && [b] & [c]");
        assert_eq!(p("a |& b"), "[a] | [b]");
        assert_eq!(p(""), "");
        assert_eq!(p("   ;;  "), "");
    }

    #[test]
    fn pipes_mark_both_sides() {
        let items = parse("a | b | c; d").unwrap();
        let piped: Vec<bool> = items.iter().map(|i| i.piped).collect();
        assert_eq!(piped, [true, true, true, false]);
    }

    #[test]
    fn quoting() {
        assert_eq!(
            p(r#"echo "a; b && c" 'd | e' f\ g"#),
            "[echo a; b && c d | e f g]"
        );
        assert_eq!(p(r#"echo "say \"hi\" \$x""#), r#"[echo say "hi" $x]"#);
        assert_eq!(p(r#"echo $'a\tb' "x"'y'z"#), "[echo a\tb xyz]");
        assert_eq!(p("g\\it sw\"itch\" 'x'"), "[git switch x]");
        assert!(parse(r#"echo "unterminated"#).is_err());
        assert!(parse("echo 'unterminated").is_err());
    }

    #[test]
    fn variables_and_tilde() {
        assert_eq!(
            p("cd $HOME/src ${PWD} \"$X\"/y"),
            "[cd ${HOME}/src ${PWD} ${X}/y]"
        );
        assert_eq!(p("cd ~/src ~ a~b ~user/x"), "[cd ~/src ~ a~b ~user/x]");
        assert_eq!(
            p("echo $1 $? ${x:-y} $((1+2)) $"),
            "[echo <?> <?> <?> <?> $]"
        );
        assert_eq!(p("cd '~/x' \"~/y\""), "[cd ~/x ~/y]");
        let w = &match &parse("cd '~/x'").unwrap()[0].node {
            Node::Simple { words, .. } => words.clone(),
            _ => unreachable!(),
        }[1];
        assert_eq!(
            w.parts,
            vec![Part::Lit("~/x".into())],
            "a quoted tilde is not the home folder"
        );
    }

    #[test]
    fn subshells_and_substitution() {
        assert_eq!(
            p("(cd x && git status) && y"),
            "([cd x] && [git status]) && [y]"
        );
        assert_eq!(
            p("echo $(git branch | head -1) end"),
            "[echo $<[git branch] | [head -1]> end]"
        );
        assert_eq!(
            p("echo `git rev-parse HEAD`"),
            "[echo $<[git rev-parse HEAD]>]"
        );
        assert_eq!(p("echo \"x $(a \"b c\") y\""), "[echo x $<[a b c]> y]");
        assert_eq!(p("diff <(git show a) <(git show b)"), "[diff]");
        assert!(parse("(a; b").is_err());
        assert!(parse("echo $(a").is_err());
        assert!(parse("echo `a").is_err());
    }

    #[test]
    fn process_substitution_is_kept_for_the_walker() {
        let items = parse("diff <(git switch x)").unwrap();
        match &items[0].node {
            Node::Simple { redirs, .. } => assert!(
                matches!(&redirs[0].parts[0], Part::Subst(inner) if show(inner) == "[git switch x]")
            ),
            _ => unreachable!(),
        }
    }

    #[test]
    fn redirections_are_not_words() {
        assert_eq!(p("git status > out.txt 2>&1"), "[git status]");
        assert_eq!(p("git status 2>/dev/null >>log &>all"), "[git status]");
        assert_eq!(p("cat < in > out; x"), "[cat] [x]");
        assert_eq!(p("echo 2 > f"), "[echo 2]");
        assert_eq!(p("echo a>b"), "[echo a]");
    }

    #[test]
    fn here_documents_are_skipped() {
        let src = "cat <<EOF > f && echo done\ngit switch a\n  git checkout b\nEOF\ngit status";
        assert_eq!(p(src), "[cat] && [echo done] [git status]");
        assert_eq!(p("cat <<-'END'\n\tgit switch a\n\tEND\nls"), "[cat] [ls]");
        assert_eq!(p("cat <<\"E\"\ngit switch a\nE\n"), "[cat]");
        assert_eq!(p("cat <<EOF\nnever closed\ngit switch a"), "[cat]");
        assert_eq!(p("cat <<<'git switch a'"), "[cat]");
        assert_eq!(p("a <<X; b <<Y\n1\nX\n2\nY\nc"), "[a] [b] [c]");
    }

    #[test]
    fn comments() {
        assert_eq!(p("git status # git switch x\nls"), "[git status] [ls]");
        assert_eq!(p("# only a comment"), "");
        assert_eq!(p("echo a#b"), "[echo a#b]");
    }

    #[test]
    fn line_continuation() {
        assert_eq!(p("git \\\n  switch \\\n  x"), "[git switch x]");
    }

    #[test]
    fn compound_commands_fall_apart_into_simple_ones() {
        assert_eq!(
            p("if [ -d x ]; then git switch y; fi"),
            "[if [ -d x ]] [then git switch y] [fi]"
        );
        assert_eq!(
            p("for d in a b; do (cd $d && git pull); done"),
            "[for d in a b] [do] ([cd ${d}] && [git pull]) [done]"
        );
        assert_eq!(p("{ git switch x; }"), "[{ git switch x] [}]");
        assert_eq!(p("f() { git switch x; }"), "[f] () [{ git switch x] [}]");
        assert_eq!(
            p("case $x in a) git switch y ;; esac"),
            "[case ${x} in a] [git switch y] [esac]"
        );
    }

    #[test]
    fn arithmetic_and_arrays() {
        assert_eq!(p("((i++)); a=(1 2 3); echo ${a[0]}"), "[a=<?>] [echo <?>]");
        assert_eq!(
            p("((cd a; git x) | cat)"),
            "(([cd a] [git x]) | [cat])",
            "not arithmetic: read as subshells"
        );
        assert_eq!(p("echo $((1 + (2 * 3))) x"), "[echo <?> x]");
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        let deep = "( ".repeat(200) + "x" + &" )".repeat(200);
        assert_eq!(parse(&deep).unwrap_err().0, "nesting too deep");
        let subst = "$(".repeat(200) + "x" + &")".repeat(200);
        assert!(parse(&format!("echo {subst}")).is_err());
    }

    #[test]
    fn never_panics_and_always_ends_on_odd_input() {
        // A small deterministic generator over the characters that matter to the reader.
        let alphabet: Vec<&str> = vec![
            "a", " ", "\n", ";", "&", "|", "(", ")", "`", "'", "\"", "\\", "$", "{", "}", "<", ">",
            "#", "~", "=", "-", "git", "<<", "EOF", "$(", "${", "&&", "||", "2>", "é", "\t", "\r",
            "0",
        ];
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..4000 {
            let len = (next() % 40) as usize;
            let s: String = (0..len)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect();
            let _ = parse(&s); // Ok or Err, never a panic or a hang
        }
        for s in [
            "$", "$(", "${", "<<", "<<-", "\\", "a\\", ">", "2>", "&>", "~", "((", "$((", "=(",
            "a=(", "<(", "`", "$'", "$\"",
        ] {
            let _ = parse(s);
        }
    }
}
