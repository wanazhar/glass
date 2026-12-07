| Role | Case | Pass | Tools ran | Rendered in chat | Seconds |
| --- | --- | --- | --- | --- | --- |
| engineer | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 20 |
| engineer | reverse-split | pass | web_fetch, web_search | yes | 126 |
| engineer | ask-finance | pass | glass.marble.ask | yes | 65 |
| engineer | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 20 |
| engineer | pebbles | pass | subagent, web_fetch | yes | 106 |
| designer | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 25 |
| designer | reverse-split | pass | web_fetch, web_search | yes | 101 |
| designer | ask-finance | pass | glass.marble.ask | yes | 50 |
| designer | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 30 |
| designer | pebbles | pass | subagent, web_fetch | yes | 252 |
| researcher | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 20 |
| researcher | reverse-split | pass | web_fetch, web_search | yes | 217 |
| researcher | ask-finance | pass | glass.marble.ask | yes | 66 |
| researcher | chart | pass | glass.chart.create | yes (Spending_by_Month.glass-chart.json) | 20 |
| researcher | pebbles | pass | state, subagent, web_fetch | yes | 364 |
| reviewer | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png, Your_desktop_right_now.png) | 25 |
| reviewer | reverse-split | pass | web_fetch, web_search | yes | 147 |
| reviewer | ask-finance | pass | glass.marble.ask | yes | 61 |
| reviewer | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 20 |
| reviewer | pebbles | pass | subagent, web_fetch | yes | 187 |
| finance | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 30 |
| finance | reverse-split | pass | web_search | yes | 96 |
| finance | ask-finance | pass | — | yes | 30 |
| finance | chart | pass | glass.chart.create | yes (Spending_by_Month.glass-chart.json) | 20 |
| finance | pebbles | pass | subagent, web_fetch, web_search | yes | 293 |
| shopper | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 20 |
| shopper | reverse-split | FAIL | subagent, web_search | no | 904 |
| shopper | ask-finance | pass | glass.marble.ask | yes | 237 |
| shopper | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 20 |
| shopper | pebbles | pass | subagent | yes | 122 |

29 of 30 cases passed.
