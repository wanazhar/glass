| Role | Case | Pass | Tools ran | Rendered in chat | Seconds |
| --- | --- | --- | --- | --- | --- |
| marble | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 30 |
| marble | reverse-split | pass | web_fetch, web_search | yes | 130 |
| marble | ask-finance | pass | glass.marble.ask | yes | 75 |
| marble | chart | pass | glass.chart.create | yes (Spending__Jan_Mar.glass-chart.json) | 20 |
| marble | pebbles | pass | subagent, web_fetch | yes | 146 |
| lead | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 30 |
| lead | reverse-split | FAIL | glass.marble.handoff | no | 906 |
| lead | ask-finance | pass | glass.marble.ask | yes | 888 |
| lead | chart | pass | glass.chart.create | yes (Spending_by_Month.glass-chart.json) | 25 |
| lead | pebbles | pass | subagent, web_fetch | yes | 381 |
| engineer | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 40 |
| engineer | reverse-split | pass | state, web_fetch, web_search | yes | 171 |
| engineer | ask-finance | pass | glass.marble.ask | yes | 60 |
| engineer | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 20 |
| engineer | pebbles | pass | subagent, web_fetch | yes | 116 |
| designer | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 30 |
| designer | reverse-split | pass | web_fetch, web_search | yes | 231 |
| designer | ask-finance | pass | glass.marble.ask | yes | 55 |
| designer | chart | pass | glass.chart.create | yes (Spending_by_Month.glass-chart.json) | 20 |
| designer | pebbles | pass | subagent | yes | 292 |
| researcher | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 30 |
| researcher | reverse-split | FAIL | state, subagent, web_fetch, web_search | no | 901 |
| researcher | ask-finance | pass | glass.marble.ask | yes | 327 |
| researcher | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 20 |
| researcher | pebbles | pass | state, subagent, web_fetch | yes | 317 |
| reviewer | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 20 |
| reviewer | reverse-split | pass | web_search | yes | 161 |
| reviewer | ask-finance | pass | glass.marble.ask | yes | 55 |
| reviewer | chart | pass | glass.chart.create | yes (Spending_by_Month.glass-chart.json) | 25 |
| reviewer | pebbles | pass | subagent, web_fetch | yes | 217 |
| finance | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 25 |
| finance | reverse-split | pass | web_fetch, web_search | yes | 111 |
| finance | ask-finance | pass | — | yes | 25 |
| finance | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 20 |
| finance | pebbles | pass | state, subagent, web_fetch | yes | 156 |
| shopper | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 25 |
| shopper | reverse-split | pass | web_fetch, web_search | yes | 66 |
| shopper | ask-finance | pass | glass.marble.ask | yes | 30 |
| shopper | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 20 |
| shopper | pebbles | pass | subagent | yes | 131 |

38 of 40 cases passed.
