# QA report — FBR-101 · crypto-trading-bot: commit, merge e limpeza de branches

- **Data**: 2026-11-17 · **QA**: QA 8 (run Paperclip `7522be83-bb5e-4b3c-8d4a-8f1966c836e2`)
- **Estado verificado**: `master` @ `763b1ef` (entrega do dev, base `41c7679`), execução in place, sem branch `factory/*` e sem PR
- **Resultado**: **9/9 cenários passaram** — card movido para PO review (`in_review` + `col:po-review`)
- **Evidência bruta**: [verification.txt](verification.txt) (saídas reais, somente leitura; nenhum segredo, nenhum caminho fora do repo)
- Repo sem suíte de testes (`verify: ""` no `.docs/STATUS.md`, sem `AGENTS.md`): a verificação é o estado do git + a leitura do `STATUS.md`, conforme o bloco Verification do card. Todos os cenários são **integração** (estado do repositório); não há tela, então não há screenshot.

## Cenários

| # | Cenário | Tipo | Comando que prova | Resultado | Evidência |
|---|---|---|---|---|---|
| T1 | Happy path (Gherkin 1): árvore limpa após o commit | integração | `git status --porcelain` vazio; `git show --name-only 763b1ef` lista só `.docs/STATUS.md`; `git diff --stat 41c7679...HEAD` = 1 arquivo, +19/−0 | **pass** | verification.txt §1, §5 |
| T2 | Só `master` local e remoto | integração | `git branch --format='%(refname:short)'` → `master`; `git branch -a` → `master` + `origin/HEAD`→`origin/master`; `git ls-remote --heads origin` → só `refs/heads/master` | **pass** | verification.txt §1, §4 |
| T3 | Nenhum commit perdido | integração | `git merge-base --is-ancestor 41c7679 master` exit 0; `git rev-list --count 41c7679` = 35 e `master` = 36; `git fsck --unreachable --no-reflogs` = 89 objetos (5 commits / 34 blobs / 50 trees), sem regressão e sem `gc`/`prune` | **pass** | verification.txt §2, §3 |
| T4 | `STATUS.md` válido | integração | seis chaves na ordem `status-md`; `updated: 2026-11-17`; `next_step` começa por verbo ("Start") e o plano `2026-09-01-ai-ml-and-llm-advisor.plan.md` existe; `state`/`verify`/`blocker`/`owner_repo` inalterados | **pass** (observação 1) | verification.txt §7 |
| T5 | Sem segredo/ignorado commitado | integração | `git check-ignore -v --no-index .docs/STATUS.md` exit 1 (não ignorado); `git show --name-only 763b1ef` só o `STATUS.md`; leitura integral do arquivo sem token/chave; nenhum `bin/`/`obj/`/`.exe`/`.env` | **pass** | verification.txt §5, §6 |
| T6 | Pendência do dono (push) documentada | integração | comentário de entrega do dev lista `git push origin master`; `git rev-list --left-right --count origin/master...master` = `0 1` (remoto @ `41c7679`, local 1 à frente) | **pass** | verification.txt §4; comentário do dev (2026-11-17T03:24Z) |
| T7 | Borda (Gherkin 3): branch inesperado antes do merge | integração | `git branch -a` e `git for-each-ref` só `master` + refs de `origin`; nenhum `factory/FBR-*`/`FBR-*`; passos de merge/exclusão no-op, sem `merge-semantic-audit` necessário | **pass** | verification.txt §1, §4 |
| T8 | Borda (Gherkin 4): remoto divergente ou ilegível | integração | `git ls-remote --symref origin HEAD` → `ref: refs/heads/master`; `--heads` só `refs/heads/master`; leitura por HTTPS (SSH indisponível no sandbox, como o card prevê); branch padrão não renomeado | **pass** (observação 2) | verification.txt §4 |
| T9 | Borda (extra): sem reescrita de história | integração | `git stash list` vazio; sem tags; 1 worktree; reflog só `clone` + `commit`; contagem de objetos soltos preservada em 89 | **pass** | verification.txt §3, §8 |

## Observações (não bloqueiam)

1. **`owner_repo` vazio**: o `origin` é `FernandoMrq/crypto-trading-bot`, e o default do `status-md` preencheria esse campo. O card (T4) manda manter inalterado, então fica a critério do PO preencher em outro card — mesma observação do code review.
2. **`refs/pull/*/head` no remoto**: `git ls-remote origin` (todas as refs) mostra `refs/pull/1/head` e `refs/pull/2/head`, refs de PR do GitHub (somente leitura), **não** branches. O critério do card usa `--heads`, que lista só `refs/heads/master`; as "2 remotas" do snapshot eram `origin/master` + `origin/HEAD`.
3. **Remoto por HTTPS**: o SSH do sandbox não tem chave (como o PO previu); as leituras de `ls-remote` foram por HTTPS com `-c url."https://github.com/".insteadOf="git@github.com:"`, mesmo resultado do dev.
4. **Mensagem do commit**: o dev usou `docs: track repository status file` em vez do `docs(status): add .docs/STATUS.md` sugerido pelo `status-md`; é Conventional Commits em inglês, aditivo e de um arquivo só — aceito, sem impacto.
5. **Shift-left**: a tabela "Test scenarios" chegou ao dev como rascunho do PO. O QA confirmou T1–T6 e acrescentou as bordas T7–T9 na descrição neste run (retroativo, registrado).
6. **Evidência do QA**: o commit `docs(qa): add FBR-101 verification evidence` no topo do `master` adiciona só `.docs/qa/FBR-101/` (docs; produto intocado). O push do dono publica `763b1ef` + esse commit.

## Pendência do dono (no Aceitar — o QA não faz push)

```
git push origin master
```

Depois disso o remoto fica em `763b1ef` + evidência do QA, só com `master` (default inalterado), e `41c7679` continua ancestral de `origin/master`. Nenhum merge, nenhuma exclusão de branch e nenhuma reescrita de história neste card.
